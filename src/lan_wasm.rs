use std::sync::{Arc, Mutex};

use steel_core::command::{CommandRegistrationError, CommandRegistry};
use steel_core::server::Server;
use steel_login::ServerConnectionSession;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::WorldOptions;
use crate::world::lock;
use crate::{TW_LAN_INVALID, TwLanStatus};

pub struct Lan {
    flags: Mutex<Flags>,
}

struct Flags {
    guest_commands: bool,
    force_game_mode: bool,
}

impl Lan {
    pub fn new(_options: &WorldOptions) -> Self {
        Self {
            flags: Mutex::new(Flags {
                guest_commands: false,
                force_game_mode: true,
            }),
        }
    }

    pub fn register_commands(
        self: &Arc<Self>,
        _registry: &mut CommandRegistry,
    ) -> Result<(), CommandRegistrationError> {
        Ok(())
    }

    pub fn attach(
        &self,
        _server: &Arc<Server>,
        _tasks: &TaskTracker,
        _connection_session: &Arc<ServerConnectionSession>,
        _cancel: &CancellationToken,
    ) {
    }

    pub fn open_port(&self, _port: u16) -> i32 {
        TW_LAN_INVALID
    }

    pub fn close(&self) -> bool {
        false
    }

    pub fn shutdown(&self) {}

    pub fn set(&self, guest_commands: bool, force_game_mode: bool) {
        *lock(&self.flags) = Flags {
            guest_commands,
            force_game_mode,
        };
    }

    pub fn status(&self) -> TwLanStatus {
        let flags = lock(&self.flags);
        TwLanStatus {
            port: -1,
            guest_commands: u8::from(flags.guest_commands),
            force_game_mode: u8::from(flags.force_game_mode),
        }
    }
}
