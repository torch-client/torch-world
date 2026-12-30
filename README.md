# torch-world

Shared library that runs one offline singleplayer Minecraft world in-process, using [SteelMC](https://github.com/Steel-Foundation/SteelMC). The client's protocol bytes travel through an
in-memory pipe instead of a socket. Design inspired from [PommeMC](https://github.com/PommeMC/Client)'s singleplayer process.

## LAN hosting

`tw_lan_open` accepts players from the local network on a TCP port (0 picks a free one) and
announces the world to the multiplayer screen. `tw_lan_close` and stopping the world disconnect
them again. `/publish` and `/unpublish` do the same for the host. `tw_lan_status` reports what is
in effect, whichever side changed it.

- `tw_start` needs `player_name` for a world that is opened. `level_name` is the name shown in
  the server list; without it the save folder's name is used.
- `tw_lan_set` works while the world is closed, and its values outlive `tw_lan_close`.
- Connections are encrypted, and each player's name is checked with
  `sessionserver.mojang.com`. A player who cannot be verified still joins, with an offline
  profile, as in vanilla. Android builds have neither the encryption nor the check.
- Guest commands need `allow_commands`. They cover vanilla's gamemaster commands, not `/op`,
  `/stop` or the permission commands. Permissions saved for anyone but the host have no effect;
  they stay in the save.
- A paused world stays paused when it is opened; the caller unpauses it.
- WebAssembly builds have the functions, but `tw_lan_open` always returns `TW_LAN_INVALID`.

## Building

SteelMC comes from the public fork at
[torch-client/SteelMC](https://github.com/torch-client/SteelMC), pinned by revision in
`Cargo.toml`; cargo fetches it.

```sh
cargo build --release
```

## License

AGPL-3.0-or-later. See `LICENSE`.

Minecraft is a trademark of Mojang. This project is not affiliated with Mojang
or Microsoft.
