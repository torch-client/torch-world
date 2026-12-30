use std::any::Any;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::thread::{self, JoinHandle};

use steel_core::command::CommandRegistry;
use steel_core::permission::{PermissionGroupManager, PermissionGroupsConfig, PermissionSubjectState};
use steel_core::server::{PLAYER_SPAWN_SIZE_CHUNKS, Server, SpawnProgress};
use steel_login::{JavaTcpClient, LoginPolicy, ServerConnectionSession, offline_uuid};
use steel_registry::REGISTRY;
use steel_registry::game_rules::{GameRuleType, GameRuleValue};
use steel_utils::Identifier;
use steel_utils::text::DisplayResolutor;
use steel_utils::threading::{
    DEBUG_STACK_SIZE, available_worker_threads, worker_threads_for_available,
};
use text_components::fmt::set_display_resolutor;
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::{Settings, WorldOptions};
use crate::lan::Lan;
use crate::logger;
use crate::pipe::Pipe;

pub const TW_STARTING: u32 = 0;
pub const TW_GENERATING: u32 = 1;
pub const TW_READY: u32 = 2;
pub const TW_STOPPING: u32 = 3;
pub const TW_STOPPED: u32 = 4;
pub const TW_FAILED: u32 = 5;

const DEFAULT_GROUP: &str = "default";
const OP_GROUP: &str = "op";
const SEED_PERMISSION: &str = "minecraft.command.seed";

pub struct World {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    state: AtomicU32,
    progress: Mutex<Option<Arc<SpawnProgress>>>,
    error: Mutex<Option<String>>,
    control: Mutex<Control>,

    cancel: CancellationToken,
    stop_requested: AtomicBool,
    pipe: Arc<Pipe>,
    lan: Arc<Lan>,
}

struct Control {
    paused: bool,

    server: Option<Arc<Server>>,
}

pub struct Status {
    pub state: u32,
    pub chunks_done: u32,
    pub chunks_total: u32,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl Shared {
    fn advance(&self, state: u32) {
        self.state.fetch_max(state, Ordering::AcqRel);
    }

    fn fail(&self, reason: impl Into<String>) {
        let reason = reason.into();
        log::error!("{reason}");

        let mut error = lock(&self.error);
        if error.is_none() {
            *error = Some(reason);
        }
        drop(error);
        self.advance(TW_FAILED);
    }

    fn has_failed(&self) -> bool {
        self.state.load(Ordering::Acquire) == TW_FAILED
    }
}

impl World {
    pub fn start(options: WorldOptions) -> Self {
        let shared = Arc::new(Shared {
            state: AtomicU32::new(TW_STARTING),
            progress: Mutex::new(None),
            error: Mutex::new(None),
            control: Mutex::new(Control {
                paused: false,
                server: None,
            }),
            cancel: CancellationToken::new(),
            stop_requested: AtomicBool::new(false),
            pipe: Arc::new(Pipe::default()),
            lan: Arc::new(Lan::new(&options)),
        });

        let thread_shared = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("world".to_owned())

            .stack_size(DEBUG_STACK_SIZE)
            .spawn(move || world_thread(&thread_shared, options));
        let thread = match spawned {
            Ok(handle) => Some(handle),
            Err(error) => {
                shared.fail(format!("failed to spawn the world thread: {error}"));
                shared.pipe.close_all();
                None
            }
        };
        #[cfg(target_family = "wasm")]
        if thread.is_some() {
            host::spawn_emitter(&shared);
        }

        Self {
            shared,
            thread: Mutex::new(thread),
        }
    }

    pub fn status(&self) -> Status {
        let state = self.shared.state.load(Ordering::Acquire);
        let (chunks_done, chunks_total) = lock(&self.shared.progress)
            .as_ref()
            .map_or((0, 0), |progress| {
                (to_u32(progress.done()), to_u32(progress.total()))
            });
        Status {
            state,
            chunks_done,
            chunks_total,
        }
    }

    pub fn pipe(&self) -> &Pipe {
        &self.shared.pipe
    }

    pub fn lan(&self) -> &Lan {
        &self.shared.lan
    }

    pub fn set_paused(&self, paused: bool) {
        let mut control = lock(&self.shared.control);
        control.paused = paused;
        if let Some(server) = &control.server {
            server.tick_rate_manager.write().set_frozen(paused);
        }
    }

    pub fn save(&self) {
        if let Some(server) = &lock(&self.shared.control).server {
            server.request_save();
        }
    }

    pub fn stop(&self) {
        let shared = &self.shared;
        shared.stop_requested.store(true, Ordering::Release);
        shared.advance(TW_STOPPING);
        shared.cancel.cancel();
        shared.pipe.close_input();
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }

    pub fn join(&self) {
        let Some(handle) = lock(&self.thread).take() else {
            return;
        };
        if !handle.is_finished() {
            self.stop();
        }

        let _ = handle.join();
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}

fn world_thread(shared: &Arc<Shared>, options: WorldOptions) {
    if let Some(save_path) = options.absolute_save_path() {
        logger::install(&save_path);
    }
    static RESOLUTOR: Once = Once::new();

    RESOLUTOR.call_once(|| {
        let _ = set_display_resolutor(&DisplayResolutor);
    });

    let result = panic::catch_unwind(AssertUnwindSafe(|| match options.resolve() {
        Ok(settings) => run_runtimes(shared, settings),
        Err(reason) => shared.fail(reason),
    }));
    if let Err(payload) = result {
        shared.fail(format!("world thread panicked: {}", panic_message(&*payload)));
    }

    shared.pipe.close_all();
    shared.advance(TW_STOPPED);
    logger::close();
}

#[cfg(not(target_family = "wasm"))]
fn enable_drivers(builder: &mut Builder) -> &mut Builder {
    builder.enable_all()
}

#[cfg(target_family = "wasm")]
fn enable_drivers(builder: &mut Builder) -> &mut Builder {
    builder.enable_time()
}

#[cfg(target_family = "wasm")]
mod host {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use super::Shared;

    const EMIT_CHUNK: usize = 64 * 1024;
    const EMIT_WAIT: Duration = Duration::from_secs(3600);

    #[link(wasm_import_module = "torch_world_host")]
    unsafe extern "C" {
        fn emit(ptr: *const u8, len: usize);
    }

    pub(super) fn spawn_emitter(shared: &Arc<Shared>) {
        let emitter = Arc::clone(shared);
        let spawned = thread::Builder::new().name("pipe".to_owned()).spawn(move || {
            let mut buf = vec![0_u8; EMIT_CHUNK];
            while let Some(count) = emitter.pipe.read_to_client(&mut buf, EMIT_WAIT) {
                if count > 0 {
                    unsafe { emit(buf.as_ptr(), count) };
                }
            }
        });
        if let Err(error) = spawned {
            shared.fail(format!("failed to spawn the pipe thread: {error}"));
            shared.pipe.close_all();
        }
    }
}

fn run_runtimes(shared: &Arc<Shared>, settings: Settings) {
    let worker_threads =
        worker_threads_for_available(settings.runtime_threads, available_worker_threads());
    let chunk_runtime = match enable_drivers(
        Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .thread_name("chunk-worker"),
    )
    .build()
    {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            shared.fail(format!("failed to build the chunk runtime: {error}"));
            return;
        }
    };
    let main_runtime = match enable_drivers(
        Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .thread_name("main-worker"),
    )
    .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            shared.fail(format!("failed to build the main runtime: {error}"));
            return;
        }
    };

    main_runtime.block_on(run_world(
        Arc::clone(shared),
        Arc::clone(&chunk_runtime),
        settings,
    ));

    drop(main_runtime);
    if let Err(chunk_runtime) = Arc::try_unwrap(chunk_runtime) {
        log::warn!("The chunk runtime is still referenced after shutdown; leaving it running");
        drop(chunk_runtime);
    }
}

async fn run_world(shared: Arc<Shared>, chunk_runtime: Arc<Runtime>, settings: Settings) {
    let cancel = shared.cancel.clone();
    log::info!("Starting world in {}", settings.save_path.display());

    if let Err(error) = steel_worldgen::data::install(&settings.worldgen_data) {
        shared.fail(format!(
            "invalid worldgen data in {}: {error}",
            settings.worldgen_data.display()
        ));
        return;
    }

    if let Err(error) = steel_registry::structure_data::install(&settings.structure_data) {
        shared.fail(format!(
            "invalid structure data in {}: {error}",
            settings.structure_data.display()
        ));
        return;
    }

    let mut groups = PermissionGroupsConfig::default();
    if let Some(everyone) = groups.groups.get_mut(DEFAULT_GROUP) {
        everyone.allow.push(SEED_PERMISSION.to_owned());
    }
    if settings.allow_commands && settings.player_name.is_none() {
        log::warn!("allow_commands without player_name: granting operator permissions to everyone");
        groups.default_groups.push(OP_GROUP.to_owned());
    }

    let permission_groups = match PermissionGroupManager::transient(groups) {
        Ok(manager) => manager,
        Err(error) => {
            shared.fail(format!("invalid permission groups: {error}"));
            return;
        }
    };

    let mut commands = CommandRegistry::new();
    if let Err(error) = shared.lan.register_commands(&mut commands) {
        shared.fail(format!("failed to register the LAN commands: {error}"));
        return;
    }

    let server = match Server::new_with_commands(
        chunk_runtime,
        cancel.clone(),
        settings.runtime,
        settings.worlds,
        permission_groups,
        commands,
    )
    .await
    {
        Ok(server) => Arc::new(server),
        Err(error) => {
            shared.fail(format!("failed to start the server: {error}"));
            return;
        }
    };

    apply_game_rules(&server, &settings.game_rules);
    if let Some(name) = &settings.player_name {
        server.set_singleplayer_owner(offline_uuid(name));
        server.use_saved_permissions_only_for(offline_uuid(name)).await;
        set_operator(&server, name, settings.allow_commands).await;
    }

    if !cancel.is_cancelled() {
        shared.advance(TW_GENERATING);
        let progress = Arc::new(SpawnProgress::new());
        *lock(&shared.progress) = Some(Arc::clone(&progress));
        let prepared = server
            .prepare_spawn_area_with(PLAYER_SPAWN_SIZE_CHUNKS, &progress)
            .await;
        if !prepared && !cancel.is_cancelled() {
            shared.fail("failed to prepare the spawn area");
        }
    }

    if !cancel.is_cancelled() && !shared.has_failed() {
        serve(&shared, &server).await;
    }

    shared.advance(TW_STOPPING);
    server.save_and_shutdown().await;

    cancel.cancel();
    log::info!("World stopped");
}

async fn serve(shared: &Arc<Shared>, server: &Arc<Server>) {
    let cancel = shared.cancel.clone();
    let task_tracker = TaskTracker::new();

    let tick_loop = tokio::spawn({
        let server = Arc::clone(server);
        let cancel = cancel.clone();
        async move { server.run(cancel).await }
    });
    {
        let mut control = lock(&shared.control);
        if control.paused {
            server.tick_rate_manager.write().set_frozen(true);
        }
        control.server = Some(Arc::clone(server));
    }

    let connection_session = Arc::new(ServerConnectionSession::default());
    let (read, write) = shared.pipe.server_halves();
    let (client, outgoing, reader) = JavaTcpClient::from_transport(
        Box::new(read),
        Box::new(write),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        0,
        cancel.child_token(),
        Arc::clone(server),
        Arc::clone(&connection_session),
        task_tracker.clone(),
    );
    let client = Arc::new(client.with_login_policy(LoginPolicy::Memory));
    client.start_outgoing_packet_task(outgoing);
    client.start_incoming_packet_task(reader);

    drop(client);

    shared
        .lan
        .attach(server, &task_tracker, &connection_session, &cancel);
    shared.advance(TW_READY);
    log::info!("World ready");

    cancel.cancelled().await;
    shared.advance(TW_STOPPING);
    if !shared.stop_requested.load(Ordering::Acquire) {
        let reason = logger::last_error()
            .unwrap_or_else(|| "the server stopped without a stop request".to_owned());
        shared.fail(reason);
    }
    lock(&shared.control).server = None;
    shared.lan.shutdown();

    if let Err(error) = tick_loop.await {
        log::error!("Tick loop task failed: {error}");
    }
    task_tracker.close();
    task_tracker.wait().await;
}

fn apply_game_rules(server: &Server, game_rules: &[(String, String)]) {
    for (id, text) in game_rules {
        let Ok(key) = id.parse::<Identifier>() else {
            log::warn!("Ignoring game rule {id}: not a valid identifier");
            continue;
        };
        let Some(rule) = REGISTRY.game_rules.by_key(&key) else {
            log::warn!("Ignoring game rule {id}: no such rule");
            continue;
        };
        let value = match rule.value_type() {
            GameRuleType::Bool => match text.as_str() {
                "true" => GameRuleValue::new(true),
                "false" => GameRuleValue::new(false),
                _ => {
                    log::warn!("Ignoring game rule {id}: {text:?} is not true or false");
                    continue;
                }
            },
            GameRuleType::Int => match text.trim().parse::<i32>() {
                Ok(number) => GameRuleValue::new(number),
                Err(_) => {
                    log::warn!("Ignoring game rule {id}: {text:?} is not an integer");
                    continue;
                }
            },
        };
        for world in server.worlds.values() {
            if !world.set_erased_game_rule(rule, value.clone()) {
                log::warn!("Ignoring game rule {id}: {text} is out of range");
                break;
            }
        }
    }
}

async fn set_operator(server: &Arc<Server>, name: &str, operator: bool) {
    let uuid = offline_uuid(name);
    let is_operator = server
        .player_permission_state(uuid)
        .is_some_and(|state| state.groups().iter().any(|group| group == OP_GROUP));
    if is_operator == operator {
        return;
    }
    let result = server
        .try_update_player_permissions(uuid, move |state| {
            let (mut groups, overrides, metadata) = state.into_parts();
            if operator {
                groups.push(OP_GROUP.to_owned());
            } else {
                groups.retain(|group| group != OP_GROUP);
            }
            Ok::<_, Infallible>((
                PermissionSubjectState::new_with_metadata(groups, overrides, metadata),
                (),
            ))
        })
        .await;
    if let Err(error) = result {
        log::error!("Failed to update operator status for {name}: {error}");
    }
}
