use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

use serde::Deserialize;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::random::{Random as _, xoroshiro::Xoroshiro};
use steel_worldgen::biomes::BiomeSourceKind;
use steel_worldgen::density::{ColumnCache, DimensionNoises, NoiseSettings};
use steel_worldgen::density_functions::overworld::OverworldNoises;
use steel_worldgen::noise::preliminary_surface_level;
use steel_worldgen::noise_parameters::get_noise_parameters;

use crate::locator::{STACK_SIZE, absolute, install_worldgen, lock, seed_number, thread_pool};

type Cache = <OverworldNoises as DimensionNoises>::ColumnCache;
type Settings = <OverworldNoises as DimensionNoises>::Settings;

const SCAN_STEP: i32 = 8;
const SCAN_ABOVE: i32 = 16;
const SCAN_BELOW: i32 = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceOptions {
    pub seed: String,
    pub worldgen_data: String,
    #[serde(default)]
    pub threads: Option<usize>,
}

impl SurfaceOptions {
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(json).map_err(|error| error.to_string())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TwSurfacePoint {
    pub height: i16,
    pub biome: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TwSurfaceTile {
    pub x: i32,
    pub z: i32,
    pub step: u32,
    pub size: u32,
}

impl TwSurfaceTile {
    const MAX_STEP: u32 = 1024;
    const MAX_SIZE: u32 = 1024;

    fn valid(&self) -> bool {
        (1..=Self::MAX_STEP).contains(&self.step) && (1..=Self::MAX_SIZE).contains(&self.size)
    }

    fn points(&self) -> usize {
        self.size as usize * self.size as usize
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<TwSurfaceTile>,
    done: VecDeque<(TwSurfaceTile, Vec<TwSurfacePoint>)>,
    error: Option<String>,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

pub enum Poll {
    Empty,
    Ready(TwSurfaceTile),
    Failed,
}

pub struct Surface {
    shared: Arc<Shared>,
}

impl Surface {
    pub fn new(options: &SurfaceOptions) -> Result<Self, String> {
        let seed = seed_number(&options.seed)? as u64;
        let worldgen = absolute(&options.worldgen_data, "worldgen_data")?;
        let threads = options.threads.unwrap_or(1).clamp(1, 8);
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        spawn(move || worker.open(seed, &worldgen, threads))?;
        Ok(Self { shared })
    }

    pub fn request(&self, tile: TwSurfaceTile) -> bool {
        if !tile.valid() {
            return false;
        }
        lock(&self.shared.state).queue.push_back(tile);
        self.shared.wake.notify_one();
        true
    }

    pub fn poll(&self, copy: impl FnOnce(&[TwSurfacePoint]) -> bool) -> Poll {
        let mut state = lock(&self.shared.state);
        if state.error.is_some() {
            return Poll::Failed;
        }
        let Some((tile, points)) = state.done.pop_front() else {
            return Poll::Empty;
        };
        drop(state);
        if copy(&points) { Poll::Ready(tile) } else { Poll::Failed }
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.shared.state).error.clone()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.wake.notify_all();
    }
}

fn spawn(run: impl FnOnce() + Send + 'static) -> Result<(), String> {
    thread::Builder::new()
        .name("torch-world-surface".to_owned())
        .stack_size(STACK_SIZE)
        .spawn(run)
        .map(drop)
        .map_err(|error| error.to_string())
}

impl Shared {
    fn open(self: Arc<Self>, seed: u64, worldgen: &Path, threads: usize) {
        let terrain = panic::catch_unwind(AssertUnwindSafe(|| Terrain::new(seed, worldgen)))
            .unwrap_or_else(|_| Err("the surface generator panicked".to_owned()));
        let terrain = match terrain {
            Ok(terrain) => Arc::new(terrain),
            Err(error) => {
                log::error!("surface: {error}");
                lock(&self.state).error = Some(error);
                return;
            }
        };
        for _ in 1..threads {
            let (shared, terrain) = (Arc::clone(&self), Arc::clone(&terrain));
            if let Err(error) = spawn(move || shared.run(&terrain)) {
                log::warn!("surface: one thread fewer: {error}");
            }
        }
        self.run(&terrain);
    }

    fn run(&self, terrain: &Terrain) {
        while let Some(tile) = self.next() {
            let points = panic::catch_unwind(AssertUnwindSafe(|| terrain.tile(tile)));
            let mut state = lock(&self.state);
            match points {
                Ok(points) => state.done.push_back((tile, points)),
                Err(_) => state.error = Some("a surface tile panicked".to_owned()),
            }
        }
    }

    fn next(&self) -> Option<TwSurfaceTile> {
        let mut state = lock(&self.state);
        loop {
            if state.stop {
                return None;
            }
            if let Some(tile) = state.queue.pop_front() {
                return Some(tile);
            }
            state = self.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct Terrain {
    noises: Box<OverworldNoises>,
    biomes: BiomeSourceKind,
}

impl Terrain {
    fn new(seed: u64, worldgen: &Path) -> Result<Self, String> {
        install_worldgen(worldgen)?;
        let splitter = Xoroshiro::from_seed(seed).next_positional();
        let noises = Box::new(OverworldNoises::create(seed, &splitter, &get_noise_parameters()));
        let biomes = BiomeSourceKind::overworld(seed);
        let _ = thread_pool(1)?.install(|| biomes.possible_biome_refs());
        Ok(Self { noises, biomes })
    }

    fn tile(&self, tile: TwSurfaceTile) -> Vec<TwSurfacePoint> {
        let (step, size) = (tile.step as i32, tile.size as usize);
        let mut out = vec![TwSurfacePoint::default(); tile.points()];
        let mut cache = Cache::default();
        let mut sampler = self.biomes.chunk_sampler();
        for (row, points) in out.chunks_exact_mut(size).enumerate() {
            let block_z = tile.z + row as i32 * step;
            for (column, point) in points.iter_mut().enumerate() {
                let block_x = tile.x + column as i32 * step;
                let height = self.height(&mut cache, block_x, block_z);
                let biome = sampler.sample(block_x >> 2, height >> 2, block_z >> 2);
                *point = TwSurfacePoint {
                    height: height as i16,
                    biome: biome.id.get().copied().unwrap_or(0) as u16,
                };
            }
        }
        out
    }

    fn height(&self, cache: &mut Cache, x: i32, z: i32) -> i32 {
        let min_y = Settings::MIN_Y;
        let max_y = min_y + Settings::HEIGHT - 1;
        let estimate = preliminary_surface_level(&*self.noises, cache, x, z);
        ColumnCache::ensure(cache, x, z, &*self.noises);
        let mut solid =
            |y: i32| DimensionNoises::router_final_density(&*self.noises, cache, x, y, z) > 0.0;

        let mut y = (estimate + SCAN_ABOVE).clamp(min_y, max_y);
        if solid(y) {
            while y < max_y && solid(y + 1) {
                y += 1;
            }
            return y + 1;
        }
        let floor = (estimate - SCAN_BELOW).max(min_y);
        let mut air = y;
        loop {
            y = air - SCAN_STEP;
            if y < floor {
                return estimate.clamp(min_y, max_y);
            }
            if solid(y) {
                break;
            }
            air = y;
        }
        while air - y > 1 {
            let middle = (air + y) / 2;
            if solid(middle) {
                y = middle;
            } else {
                air = middle;
            }
        }
        air
    }
}

pub fn biome_name(id: usize) -> Option<String> {
    REGISTRY.biomes.by_id(id).map(|biome| biome.key.to_string())
}
