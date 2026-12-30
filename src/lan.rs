use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use steel_core::command::{
    CommandArgument, CommandContext, CommandError, CommandNode, CommandRegistration,
    CommandRegistrationError, CommandRegistry, CommandSource, argument, literal,
};
use steel_core::permission::{PermissionGroupConfig, PermissionGroupsConfig};
use steel_core::server::Server;
use steel_login::{
    JavaTcpClient, LoginPolicy, ServerConnectionSession, SessionCheck, offline_uuid,
};
use steel_utils::{Identifier, translations};
use text_components::format::Color;
use text_components::interactivity::{ClickEvent, HoverEvent};
use text_components::{Modifier, TextComponent};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::WorldOptions;
use crate::world::lock;
use crate::{TW_LAN_INVALID, TW_LAN_PORT_UNAVAILABLE, TwLanStatus};

const FIRST_GUEST_ID: u64 = 1;
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

const ANNOUNCE_ADDRESS: (Ipv4Addr, u16) = (Ipv4Addr::new(224, 0, 2, 60), 4445);
const ANNOUNCE_INTERVAL: Duration = Duration::from_millis(1500);

const ANY_FREE_PORT: u16 = 0;
const MAX_PORT: i32 = 65535;

const GUEST_GROUP: &str = "lan_guest";
const GUEST_PERMISSIONS: [&str; 34] = [
    "minecraft.selector",
    "minecraft.selector.advanced",
    "minecraft.command.advancement",
    "minecraft.command.clear",
    "minecraft.command.damage",
    "minecraft.command.defaultgamemode",
    "minecraft.command.difficulty",
    "minecraft.command.enchant",
    "minecraft.command.execute",
    "minecraft.command.experience",
    "minecraft.command.fill",
    "minecraft.command.gamemode",
    "minecraft.command.gamerule",
    "minecraft.command.give",
    "minecraft.command.kill",
    "minecraft.command.locate",
    "minecraft.command.playsound",
    "minecraft.command.reload",
    "minecraft.command.return",
    "minecraft.command.say",
    "minecraft.command.setblock",
    "minecraft.command.setworldspawn",
    "minecraft.command.spawnpoint",
    "minecraft.command.stopsound",
    "minecraft.command.summon",
    "minecraft.command.swing",
    "minecraft.command.tag",
    "minecraft.command.teleport",
    "minecraft.command.tellraw",
    "minecraft.command.time",
    "minecraft.command.title",
    "minecraft.command.version",
    "minecraft.command.weather",
    "minecraft.command.worldborder",
];

pub struct Lan {
    host_name: Option<String>,
    motd: String,
    commands_allowed: bool,
    hardcore: bool,
    next_guest_id: Arc<AtomicU64>,
    rules: watch::Sender<Rules>,
    state: Mutex<State>,
}

struct State {
    attached: Option<Attached>,
    session: Option<Session>,
    guest_commands: bool,
    force_game_mode: bool,
}

#[derive(Clone)]
struct Attached {
    server: Arc<Server>,
    runtime: Handle,
    tasks: TaskTracker,
    connection_session: Arc<ServerConnectionSession>,
}

struct Session {
    port: u16,
    listener: SharedListener,
    cancel: CancellationToken,
}

type SharedListener = Arc<Mutex<Option<TcpListener>>>;

#[derive(Clone, Copy, Default)]
struct Rules {
    guest_commands: bool,
    force_game_mode: bool,
}

enum OpenError {
    NotReady,
    AlreadyOpen(u16),
    PortUnavailable,
}

impl Lan {
    pub fn new(options: &WorldOptions) -> Self {
        Self {
            host_name: options.host_name().map(str::to_owned),
            motd: options.motd(),
            commands_allowed: options.commands_allowed(),
            hardcore: options.is_hardcore(),
            next_guest_id: Arc::new(AtomicU64::new(FIRST_GUEST_ID)),
            rules: watch::Sender::new(Rules::default()),
            state: Mutex::new(State {
                attached: None,
                session: None,
                guest_commands: false,
                force_game_mode: true,
            }),
        }
    }

    pub fn register_commands(
        self: &Arc<Self>,
        registry: &mut CommandRegistry,
    ) -> Result<(), CommandRegistrationError> {
        let lan = Arc::clone(self);
        registry.register(CommandRegistration::new(
            Identifier::vanilla_static("publish"),
            move || publish_command(&lan),
        ))?;
        let lan = Arc::clone(self);
        registry.register(CommandRegistration::new(
            Identifier::vanilla_static("unpublish"),
            move || unpublish_command(lan),
        ))?;
        Ok(())
    }

    pub fn attach(
        &self,
        server: &Arc<Server>,
        tasks: &TaskTracker,
        connection_session: &Arc<ServerConnectionSession>,
        cancel: &CancellationToken,
    ) {
        tasks.spawn(apply_rules(
            Arc::clone(server),
            self.rules.subscribe(),
            cancel.clone(),
        ));
        lock(&self.state).attached = Some(Attached {
            server: Arc::clone(server),
            runtime: Handle::current(),
            tasks: tasks.clone(),
            connection_session: Arc::clone(connection_session),
        });
    }

    pub fn open_port(&self, port: u16) -> i32 {
        match self.open(port, None) {
            Ok(port) => i32::from(port),
            Err(OpenError::PortUnavailable) => TW_LAN_PORT_UNAVAILABLE,
            Err(OpenError::NotReady | OpenError::AlreadyOpen(_)) => TW_LAN_INVALID,
        }
    }

    fn open(&self, port: u16, guest_commands: Option<bool>) -> Result<u16, OpenError> {
        let mut state = lock(&self.state);
        if let Some(session) = &state.session {
            return Err(OpenError::AlreadyOpen(session.port));
        }
        let (Some(host_name), Some(attached)) = (self.host_name.clone(), state.attached.clone())
        else {
            return Err(OpenError::NotReady);
        };
        if let Some(guest_commands) = guest_commands {
            state.guest_commands = guest_commands;
        }

        let (listener, port) = listen(port, &attached.runtime).map_err(|error| {
            log::warn!("Could not open the world to LAN on port {port}: {error}");
            OpenError::PortUnavailable
        })?;
        let listener = Arc::new(Mutex::new(Some(listener)));
        let cancel = CancellationToken::new();

        let guests = Guests {
            attached: attached.clone(),
            login_policy: LoginPolicy::Lan {
                host_name,
                session_check: session_check(),
            },
            next_id: Arc::clone(&self.next_guest_id),
            cancel: cancel.clone(),
        };
        attached
            .tasks
            .spawn_on(guests.accept(Arc::clone(&listener)), &attached.runtime);
        attached.tasks.spawn_on(
            announce(self.motd.clone(), port, cancel.clone()),
            &attached.runtime,
        );

        state.session = Some(Session {
            port,
            listener,
            cancel,
        });
        self.update_rules(&state);
        log::info!("World opened to LAN on port {port}");
        Ok(port)
    }

    pub fn close(&self) -> bool {
        let (session, players) = {
            let mut state = lock(&self.state);
            let Some(session) = state.session.take() else {
                return false;
            };
            drop(lock(&session.listener).take());
            self.update_rules(&state);
            let players = state
                .attached
                .as_ref()
                .map(|attached| attached.server.get_players())
                .unwrap_or_default();
            (session, players)
        };

        let host = self.host_name.as_deref().map(offline_uuid);
        for player in players {
            if Some(player.gameprofile.id()) != host {
                player.disconnect(&translations::MULTIPLAYER_DISCONNECT_SERVER_SHUTDOWN);
            }
        }
        session.cancel.cancel();
        log::info!("World closed to LAN");
        true
    }

    pub fn shutdown(&self) {
        self.close();
        lock(&self.state).attached = None;
    }

    pub fn set(&self, guest_commands: bool, force_game_mode: bool) {
        let mut state = lock(&self.state);
        state.guest_commands = guest_commands;
        state.force_game_mode = force_game_mode;
        self.update_rules(&state);
    }

    pub fn status(&self) -> TwLanStatus {
        let state = lock(&self.state);
        TwLanStatus {
            port: state
                .session
                .as_ref()
                .map_or(-1, |session| i32::from(session.port)),
            guest_commands: u8::from(state.guest_commands),
            force_game_mode: u8::from(state.force_game_mode),
        }
    }

    fn update_rules(&self, state: &State) {
        let published = state.session.is_some();
        self.rules.send_replace(Rules {
            guest_commands: published && state.guest_commands && self.commands_allowed,
            force_game_mode: published && state.force_game_mode && !self.hardcore,
        });
    }

    fn is_host(&self, source: CommandSource<'_>) -> bool {
        let host = self.host_name.as_deref().map(offline_uuid);
        source
            .player()
            .is_some_and(|player| Some(player.gameprofile.id()) == host)
    }
}

fn listen(port: u16, runtime: &Handle) -> io::Result<(TcpListener, u16)> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let _context = runtime.enter();
    Ok((TcpListener::from_std(listener)?, port))
}

#[cfg(not(target_os = "android"))]
fn session_check() -> Option<SessionCheck> {
    Some(crate::session_check::session_check())
}

#[cfg(target_os = "android")]
fn session_check() -> Option<SessionCheck> {
    None
}

struct Guests {
    attached: Attached,
    login_policy: LoginPolicy,
    next_id: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Guests {
    async fn accept(self, listener: SharedListener) {
        loop {
            let accepted = tokio::select! {
                biased;
                () = self.cancel.cancelled() => return,
                accepted = poll_fn(|context| {
                    lock(&listener)
                        .as_ref()
                        .map_or(Poll::Pending, |listener| listener.poll_accept(context))
                }) => accepted,
            };
            match accepted {
                Ok((stream, address)) => self.welcome(stream, address),
                Err(error) => {
                    log::warn!("Could not accept a LAN connection: {error}");
                    tokio::select! {
                        biased;
                        () = self.cancel.cancelled() => return,
                        () = sleep(ACCEPT_RETRY_DELAY) => {}
                    }
                }
            }
        }
    }

    fn welcome(&self, stream: TcpStream, address: SocketAddr) {
        if let Err(error) = stream.set_nodelay(true) {
            log::debug!("Could not disable packet delay for {address}: {error}");
        }
        let (client, outgoing, reader) = JavaTcpClient::new(
            stream,
            address,
            self.next_id.fetch_add(1, Ordering::Relaxed),
            self.cancel.child_token(),
            Arc::clone(&self.attached.server),
            Arc::clone(&self.attached.connection_session),
            self.attached.tasks.clone(),
        );
        let client = Arc::new(client.with_login_policy(self.login_policy.clone()));
        client.start_outgoing_packet_task(outgoing);
        client.start_incoming_packet_task(reader);
    }
}

async fn announce(motd: String, port: u16, cancel: CancellationToken) {
    let message = format!("[MOTD]{motd}[/MOTD][AD]{port}[/AD]");
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        result = send_announcements(message.as_bytes()) => result,
    };
    if let Err(error) = result {
        log::warn!("Stopped announcing the world on the local network: {error}");
    }
}

async fn send_announcements(message: &[u8]) -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, ANY_FREE_PORT)).await?;
    loop {
        socket.send_to(message, ANNOUNCE_ADDRESS).await?;
        sleep(ANNOUNCE_INTERVAL).await;
    }
}

async fn apply_rules(
    server: Arc<Server>,
    mut rules: watch::Receiver<Rules>,
    cancel: CancellationToken,
) {
    let mut guests_have_commands = false;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            changed = rules.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
        let wanted = *rules.borrow_and_update();
        if wanted.guest_commands != guests_have_commands {
            let result = server
                .update_permission_groups(move |groups| {
                    set_guest_group(groups, wanted.guest_commands);
                })
                .await;
            match result {
                Ok(()) => guests_have_commands = wanted.guest_commands,
                Err(error) => log::error!("Failed to change guest commands: {error}"),
            }
        }
        server.set_force_game_mode(wanted.force_game_mode);
    }
}

fn set_guest_group(groups: &mut PermissionGroupsConfig, enabled: bool) {
    groups.default_groups.retain(|group| group != GUEST_GROUP);
    groups.groups.remove(GUEST_GROUP);
    if enabled {
        groups.default_groups.push(GUEST_GROUP.to_owned());
        groups.groups.insert(
            GUEST_GROUP.to_owned(),
            PermissionGroupConfig {
                allow: GUEST_PERMISSIONS.map(str::to_owned).to_vec(),
                ..PermissionGroupConfig::default()
            },
        );
    }
}

fn publish_command(lan: &Arc<Lan>) -> CommandNode {
    let host = Arc::clone(lan);
    let default = Arc::clone(lan);
    let with_commands = Arc::clone(lan);
    let with_port = Arc::clone(lan);
    literal("publish")
        .requires(move |source| host.is_host(source))
        .executes(move |context| publish(&default, context, ANY_FREE_PORT, false))
        .then(
            argument("allowCommands", CommandArgument::boolean())
                .executes(move |context| {
                    let guest_commands = context.boolean("allowCommands")?;
                    publish(&with_commands, context, ANY_FREE_PORT, guest_commands)
                })
                .then(
                    argument("port", CommandArgument::integer(0, MAX_PORT)).executes(
                        move |context| {
                            let guest_commands = context.boolean("allowCommands")?;
                            let port = u16::try_from(context.integer("port")?)
                                .map_err(|_| publish_failed())?;
                            publish(&with_port, context, port, guest_commands)
                        },
                    ),
                ),
        )
}

fn publish(
    lan: &Lan,
    context: &CommandContext<'_>,
    port: u16,
    guest_commands: bool,
) -> Result<i32, CommandError> {
    let port = lan
        .open(port, Some(guest_commands))
        .map_err(|error| match error {
            OpenError::AlreadyOpen(port) => CommandError::new(
                translations::COMMANDS_PUBLISH_ALREADY_PUBLISHED_LAN
                    .message([TextComponent::plain(port.to_string())])
                    .component(),
            ),
            OpenError::NotReady | OpenError::PortUnavailable => publish_failed(),
        })?;
    let message = translations::COMMANDS_PUBLISH_STARTED_LAN
        .message([copy_on_click(port.to_string())])
        .component();
    context.source().send_success(&message, true);
    Ok(i32::from(port))
}

fn publish_failed() -> CommandError {
    CommandError::new(&translations::COMMANDS_PUBLISH_FAILED)
}

fn copy_on_click(text: String) -> TextComponent {
    let copy = TextComponent::plain(text.clone())
        .color(Color::Green)
        .click_event(ClickEvent::copy_to_clipboard(text.clone()))
        .hover_event(HoverEvent::show_text(&translations::CHAT_COPY_CLICK))
        .insertion(text);
    translations::CHAT_SQUARE_BRACKETS
        .message([copy])
        .component()
}

fn unpublish_command(lan: Arc<Lan>) -> CommandNode {
    let host = Arc::clone(&lan);
    literal("unpublish")
        .requires(move |source| host.is_host(source))
        .executes(move |context| {
            if !lan.close() {
                return Err(CommandError::new(
                    &translations::COMMANDS_UNPUBLISH_NOT_PUBLISHED,
                ));
            }
            let message = TextComponent::from(&translations::COMMANDS_UNPUBLISH_SUCCESS);
            context.source().send_success(&message, true);
            Ok(1)
        })
}
