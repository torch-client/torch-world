use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;
use steel_core::config::{DomainConfig, RuntimeConfig, WorldEntryConfig, WorldsConfig};
use steel_utils::Identifier;
use steel_utils::types::{Difficulty, GameType};

#[derive(Debug, Deserialize)]
pub struct WorldOptions {
    pub save_path: String,
    #[serde(default)]
    pub seed: Option<String>,
    #[serde(default)]
    pub game_mode: Option<String>,
    #[serde(default)]
    pub difficulty: Option<String>,
    #[serde(default)]
    pub allow_commands: Option<bool>,
    #[serde(default)]
    pub world_type: Option<String>,

    #[serde(default)]
    pub game_rules: BTreeMap<String, Value>,
    #[serde(default)]
    pub view_distance: Option<u32>,
    #[serde(default)]
    pub simulation_distance: Option<u32>,
    #[serde(default)]
    pub player_name: Option<String>,
    #[serde(default)]
    pub level_name: Option<String>,

    #[serde(default)]
    pub threads: Option<usize>,

    #[serde(default)]
    pub worldgen_data: Option<String>,
    #[serde(default)]
    pub structure_data: Option<String>,
}

pub struct Settings {
    pub save_path: PathBuf,

    pub worldgen_data: PathBuf,
    pub structure_data: PathBuf,
    pub runtime: RuntimeConfig,
    pub worlds: WorldsConfig,

    pub game_rules: Vec<(String, String)>,
    pub allow_commands: bool,
    pub player_name: Option<String>,

    pub runtime_threads: Option<usize>,
}

const MIN_DISTANCE: u32 = 2;
const MAX_DISTANCE: u32 = 32;
const DEFAULT_DISTANCE: u32 = 10;

const MAX_PLAYERS: u32 = 8;

const HARDCORE: &str = "hardcore";

impl WorldOptions {
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(json).map_err(|error| error.to_string())
    }

    pub fn absolute_save_path(&self) -> Option<PathBuf> {
        let path = Path::new(&self.save_path);
        path.is_absolute().then(|| path.to_path_buf())
    }

    pub fn host_name(&self) -> Option<&str> {
        self.player_name.as_deref().filter(|name| !name.is_empty())
    }

    pub fn commands_allowed(&self) -> bool {
        self.allow_commands.unwrap_or(false)
    }

    pub fn is_hardcore(&self) -> bool {
        self.game_mode.as_deref() == Some(HARDCORE)
    }

    pub fn motd(&self) -> String {
        let level_name = self
            .level_name
            .clone()
            .filter(|name| !name.is_empty())
            .or_else(|| {
                let folder = Path::new(&self.save_path).file_name()?;
                Some(folder.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        match self.host_name() {
            Some(host) => format!("{host} - {level_name}"),
            None => level_name,
        }
    }

    pub fn resolve(self) -> Result<Settings, String> {
        let motd = self.motd();
        let allow_commands = self.commands_allowed();
        let player_name = self.host_name().map(str::to_owned);
        let hardcore = self.is_hardcore();
        let save_path = self
            .absolute_save_path()
            .ok_or_else(|| format!("save_path must be absolute: {:?}", self.save_path))?;
        let worldgen_data = match self.worldgen_data.as_deref() {
            None | Some("") => {
                return Err("worldgen_data is missing: the client must supply the game's \
                     worldgen data folder (density_function, noise, noise_settings)"
                    .to_owned());
            }
            Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
            Some(path) => return Err(format!("worldgen_data must be absolute: {path:?}")),
        };
        let structure_data = match self.structure_data.as_deref() {
            None | Some("") => {
                return Err("structure_data is missing: the client must supply the game's \
                     structure template folder (data/minecraft/structure)"
                    .to_owned());
            }
            Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
            Some(path) => return Err(format!("structure_data must be absolute: {path:?}")),
        };

        let game_mode = match self.game_mode.as_deref() {
            None | Some("survival" | HARDCORE) => GameType::Survival,
            Some("creative") => GameType::Creative,
            Some(other) => return Err(format!("unknown game_mode {other:?}")),
        };
        let mut difficulty = match self.difficulty.as_deref() {
            None | Some("normal") => Difficulty::Normal,
            Some("peaceful") => Difficulty::Peaceful,
            Some("easy") => Difficulty::Easy,
            Some("hard") => Difficulty::Hard,
            Some(other) => return Err(format!("unknown difficulty {other:?}")),
        };
        if hardcore {
            log::warn!("Hardcore is not supported; running survival on hard difficulty instead");
            difficulty = Difficulty::Hard;
        }

        let view_distance = clamp_distance("view_distance", self.view_distance);
        let simulation_distance =
            clamp_distance("simulation_distance", self.simulation_distance).min(view_distance);

        let overworld_generator = overworld_generator(self.world_type.as_deref());
        let seed = self.seed.as_deref().and_then(vanilla_seed);

        let game_rules = self
            .game_rules
            .into_iter()
            .filter_map(|(id, value)| match value {
                Value::String(text) => Some((id, text)),
                Value::Bool(flag) => Some((id, flag.to_string())),
                Value::Number(number) => Some((id, number.to_string())),
                _ => {
                    log::warn!("Ignoring game rule {id}: its value must be text, a boolean or a number");
                    None
                }
            })
            .collect();

        let threads = self.threads.filter(|&n| n > 0);
        let runtime = RuntimeConfig {
            max_players: MAX_PLAYERS,
            view_distance: view_distance as u8,
            simulation_distance: simulation_distance as u8,
            online_mode: false,
            auth_server: None,
            profile_server: None,
            services_server: None,
            encryption: false,

            allow_flight: true,
            motd,
            use_favicon: false,
            favicon: String::new(),
            enforce_secure_chat: false,

            compression: None,
            server_links: None,

            chunk_generation_threads: threads,
            chunk_encoding_threads: threads.map(|n| (n / 2).max(1)),
            packet_workers: threads.map(|_| 1),
            ..RuntimeConfig::default()
        };

        let worlds = WorldsConfig {
            save_path: save_path.to_string_lossy().into_owned(),
            seed,
            default_gamemode: Some(game_mode),
            difficulty: Some(difficulty),
            storage: None,
            player_storage: None,
            domains: BTreeMap::from([(
                Identifier::VANILLA_NAMESPACE.to_owned(),
                DomainConfig {
                    default: true,
                    seed: None,
                    default_gamemode: None,
                    difficulty: None,
                    storage: None,
                    worlds: vec![
                        world_entry("overworld", overworld_generator, true),
                        world_entry("the_nether", Identifier::vanilla_static("the_nether"), false),
                        world_entry("the_end", Identifier::vanilla_static("the_end"), false),
                    ],
                },
            )]),
        };

        Ok(Settings {
            save_path,
            worldgen_data,
            structure_data,
            runtime,
            worlds,
            game_rules,
            allow_commands,
            player_name,
            runtime_threads: threads,
        })
    }
}

fn world_entry(name: &str, generator: Identifier, default: bool) -> WorldEntryConfig {
    WorldEntryConfig {
        name: name.to_owned(),
        generator,
        default,
        seed: None,
        default_gamemode: None,
        difficulty: None,
        storage: None,
        nether_portal_target: None,
        end_portal_target: None,
        config: None,
    }
}

fn clamp_distance(key: &str, value: Option<u32>) -> u32 {
    let value = value.unwrap_or(DEFAULT_DISTANCE);
    let clamped = value.clamp(MIN_DISTANCE, MAX_DISTANCE);
    if clamped != value {
        log::warn!("{key} {value} is outside {MIN_DISTANCE}..={MAX_DISTANCE}; using {clamped}");
    }
    clamped
}

fn overworld_generator(world_type: Option<&str>) -> Identifier {
    match world_type {
        None | Some("minecraft:normal" | "normal") => Identifier::vanilla_static("overworld"),
        Some("minecraft:flat" | "flat") => Identifier::vanilla_static("flat"),
        Some(other) => {
            log::warn!("World type {other} is not supported; generating a normal world");
            Identifier::vanilla_static("overworld")
        }
    }
}

pub(crate) fn vanilla_seed(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(seed) = text.parse::<i64>() {
        return Some(seed.to_string());
    }
    let hash = text
        .encode_utf16()
        .fold(0_i32, |hash, unit| hash.wrapping_mul(31).wrapping_add(i32::from(unit)));
    Some(i64::from(hash).to_string())
}
