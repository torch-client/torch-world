use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};

use serde::Deserialize;
use steel_core::chunk::Chunk;
use steel_core::chunk::section::{ChunkSection, Sections};
use steel_core::worldgen::{
    ChunkGenerator, ChunkGeneratorType, EndGenerator, NetherGenerator, OverworldGenerator,
};
use steel_registry::{REGISTRY, RegistryExt as _, TaggedRegistryExt as _, vanilla_dimension_types};
use steel_utils::{BlockPos, Identifier};
use steel_worldgen::biomes::BiomeSourceKind;
use steel_worldgen::structure::generator::{
    StructureLocateCandidate, StructureLocatePlan, squared_distance,
};

pub const TW_LOCATE_PENDING: i32 = 0;
pub const TW_LOCATE_FOUND: i32 = 1;
pub const TW_LOCATE_NOT_FOUND: i32 = 2;
pub const TW_LOCATE_IDLE: i32 = 3;

const MAX_RADIUS: i32 = 100;
pub(crate) const STACK_SIZE: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocatorOptions {
    pub seed: String,
    pub worldgen_data: String,
    pub structure_data: String,
    #[serde(default)]
    pub threads: Option<usize>,
}

impl LocatorOptions {
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(json).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy, Default)]
pub struct Found {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub chunks_checked: u32,
}

enum Outcome {
    Pending,
    Found(Found),
    NotFound(u32),
    Failed(String),
}

struct Job {
    query: String,
    dimension: u32,
    origin: BlockPos,
}

struct Shared {
    outcome: Mutex<Option<Outcome>>,
    cancel: AtomicBool,
    error: Mutex<Option<String>>,
}

pub struct Locator {
    shared: Arc<Shared>,
    jobs: Mutex<Option<Sender<Job>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Locator {
    pub fn new(options: LocatorOptions) -> Result<Self, String> {
        let seed = seed_number(&options.seed)?;
        let worldgen = absolute(&options.worldgen_data, "worldgen_data")?;
        let structures = absolute(&options.structure_data, "structure_data")?;
        let threads = options.threads.unwrap_or(2).clamp(1, 8);
        let shared = Arc::new(Shared {
            outcome: Mutex::new(None),
            cancel: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let (send, receive) = mpsc::channel();
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("torch-world-locate".to_owned())
            .stack_size(STACK_SIZE)
            .spawn(move || worker_thread(&worker, &receive, seed, &worldgen, &structures, threads))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            shared,
            jobs: Mutex::new(Some(send)),
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn start(&self, query: &str, dimension: u32, origin: [i32; 3]) -> bool {
        let mut outcome = lock(&self.shared.outcome);
        if matches!(*outcome, Some(Outcome::Pending)) {
            return false;
        }
        let jobs = lock(&self.jobs);
        let Some(jobs) = jobs.as_ref() else {
            return false;
        };
        self.shared.cancel.store(false, Ordering::Release);
        let job = Job {
            query: query.to_owned(),
            dimension,
            origin: BlockPos::new(origin[0], origin[1], origin[2]),
        };
        if jobs.send(job).is_err() {
            return false;
        }
        *outcome = Some(Outcome::Pending);
        true
    }

    pub fn poll(&self) -> (i32, Found) {
        let mut outcome = lock(&self.shared.outcome);
        match outcome.as_ref() {
            None => (TW_LOCATE_IDLE, Found::default()),
            Some(Outcome::Pending) => (TW_LOCATE_PENDING, Found::default()),
            Some(Outcome::Found(found)) => {
                let found = *found;
                *outcome = None;
                (TW_LOCATE_FOUND, found)
            }
            Some(Outcome::NotFound(checked)) => {
                let found = Found {
                    chunks_checked: *checked,
                    ..Found::default()
                };
                *outcome = None;
                (TW_LOCATE_NOT_FOUND, found)
            }
            Some(Outcome::Failed(reason)) => {
                *lock(&self.shared.error) = Some(reason.clone());
                *outcome = None;
                (-1, Found::default())
            }
        }
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Release);
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }

    pub fn join(&self) {
        self.cancel();
        lock(&self.jobs).take();
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}

pub(crate) fn seed_number(seed: &str) -> Result<i64, String> {
    crate::config::vanilla_seed(seed)
        .and_then(|text| text.parse::<i64>().ok())
        .ok_or_else(|| format!("seed is empty: {seed:?}"))
}

pub(crate) fn absolute(path: &str, name: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{name} must be absolute: {}", path.display()))
    }
}

struct Dimension {
    generator: ChunkGeneratorType,
    min_y: i32,
    height: i32,
}

fn worker_thread(
    shared: &Shared,
    jobs: &Receiver<Job>,
    seed: i64,
    worldgen: &PathBuf,
    structures: &PathBuf,
    threads: usize,
) {
    let mut setup: Option<Result<rayon::ThreadPool, String>> = None;
    let mut dimensions: [Option<Dimension>; 3] = [None, None, None];
    while let Ok(job) = jobs.recv() {
        let pool = setup.get_or_insert_with(|| prepare(worldgen, structures, threads));
        let outcome = match pool {
            Err(reason) => Outcome::Failed(reason.clone()),
            Ok(pool) => {
                let code = if job.dimension > 2 { 0 } else { job.dimension };
                let dimension = dimensions[code as usize].get_or_insert_with(|| build(code, seed, pool));
                search(shared, dimension, &job)
            }
        };
        *lock(&shared.outcome) = Some(outcome);
    }
}

fn prepare(worldgen: &PathBuf, structures: &PathBuf, threads: usize) -> Result<rayon::ThreadPool, String> {
    install_worldgen(worldgen)?;
    steel_registry::structure_data::install(structures)
        .map_err(|error| format!("invalid structure data in {}: {error}", structures.display()))?;
    thread_pool(threads)
}

pub(crate) fn install_worldgen(worldgen: &Path) -> Result<(), String> {
    steel_core::bootstrap::init_globals();
    steel_worldgen::data::install(worldgen)
        .map_err(|error| format!("invalid worldgen data in {}: {error}", worldgen.display()))
}

pub(crate) fn thread_pool(threads: usize) -> Result<rayon::ThreadPool, String> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(STACK_SIZE)
        .thread_name(|index| format!("torch-world-locate-{index}"))
        .build()
        .map_err(|error| error.to_string())
}

fn build(dimension: u32, seed: i64, pool: &rayon::ThreadPool) -> Dimension {
    let unsigned = seed as u64;
    match dimension {
        1 => Dimension {
            generator: ChunkGeneratorType::Nether(NetherGenerator::new(
                None,
                BiomeSourceKind::nether(unsigned),
                unsigned,
                pool,
            )),
            min_y: vanilla_dimension_types::THE_NETHER.min_y,
            height: vanilla_dimension_types::THE_NETHER.height,
        },
        2 => Dimension {
            generator: ChunkGeneratorType::End(EndGenerator::new(
                None,
                BiomeSourceKind::end(unsigned),
                unsigned,
                pool,
            )),
            min_y: vanilla_dimension_types::THE_END.min_y,
            height: vanilla_dimension_types::THE_END.height,
        },
        _ => Dimension {
            generator: ChunkGeneratorType::Overworld(OverworldGenerator::new(
                None,
                BiomeSourceKind::overworld(unsigned),
                unsigned,
                pool,
            )),
            min_y: vanilla_dimension_types::OVERWORLD.min_y,
            height: vanilla_dimension_types::OVERWORLD.height,
        },
    }
}

fn resolve(query: &str) -> Result<Vec<Identifier>, String> {
    let (tag, key) = match query.strip_prefix('#') {
        Some(rest) => (true, rest),
        None => (false, query),
    };
    let key = Identifier::from_str(key).map_err(|_| format!("not a structure id: {query}"))?;
    let refs = if tag {
        REGISTRY.structures.get_tag(&key)
    } else {
        REGISTRY.structures.by_key(&key).map(|structure| vec![structure])
    };
    match refs {
        Some(refs) if !refs.is_empty() => Ok(refs.iter().map(|structure| structure.key.clone()).collect()),
        _ => Err(format!("unknown structure: {query}")),
    }
}

fn search(shared: &Shared, dimension: &Dimension, job: &Job) -> Outcome {
    let structures = match resolve(&job.query) {
        Ok(structures) => structures,
        Err(reason) => return Outcome::Failed(reason),
    };
    let Some(generator) = dimension.generator.structure_generator() else {
        return Outcome::NotFound(0);
    };
    let Some(plan) = generator.locate_plan_for_structures(&structures) else {
        return Outcome::NotFound(0);
    };
    if plan.is_empty() {
        return Outcome::NotFound(0);
    }

    let mut checked = 0_u32;
    let mut best: Option<(StructureLocateCandidate, i64)> = None;
    for candidate in plan.ring_candidates(job.origin) {
        if shared.cancel.load(Ordering::Acquire) {
            return Outcome::NotFound(checked);
        }
        checked += 1;
        if present(dimension, &plan, candidate) {
            best = Some((candidate, squared_distance(candidate.locate_pos, job.origin)));
            break;
        }
    }
    if best.is_some() && !plan.has_random_spread() {
        return found(best, checked);
    }

    for radius in 0..=MAX_RADIUS {
        let mut scan = None;
        let mut scan_done = false;
        let mut any = false;
        for candidate in plan.random_spread_candidates_at_radius(job.origin, radius) {
            if shared.cancel.load(Ordering::Acquire) {
                return Outcome::NotFound(checked);
            }
            if scan != Some(candidate.scan_id()) {
                scan = Some(candidate.scan_id());
                scan_done = false;
            }
            if scan_done {
                continue;
            }
            checked += 1;
            if !present(dimension, &plan, candidate) {
                continue;
            }
            scan_done = true;
            any = true;
            let distance = squared_distance(candidate.locate_pos, job.origin);
            if best.is_none_or(|(_, current)| distance < current) {
                best = Some((candidate, distance));
            }
        }
        if any {
            return found(best, checked);
        }
    }
    found(best, checked)
}

fn found(best: Option<(StructureLocateCandidate, i64)>, checked: u32) -> Outcome {
    match best {
        Some((candidate, _)) => Outcome::Found(Found {
            x: candidate.locate_pos.0.x,
            y: candidate.locate_pos.0.y,
            z: candidate.locate_pos.0.z,
            chunks_checked: checked,
        }),
        None => Outcome::NotFound(checked),
    }
}

fn present(dimension: &Dimension, plan: &StructureLocatePlan, candidate: StructureLocateCandidate) -> bool {
    let Some(wanted) = plan.structures_for_candidate(candidate) else {
        return false;
    };
    let sections: Box<[ChunkSection]> = (0..dimension.height / 16)
        .map(|_| ChunkSection::new_empty())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let chunk = Chunk::new(
        Sections::from_owned(sections),
        candidate.chunk_pos,
        dimension.min_y,
        dimension.height,
        Weak::new(),
    );
    dimension.generator.create_structures(&chunk);
    let starts = chunk.structure_starts();
    wanted
        .iter()
        .any(|structure| starts.get(structure).is_some_and(|start| !start.pieces.is_empty()))
}
