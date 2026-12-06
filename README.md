# torch-world

Shared library that runs one offline singleplayer Minecraft world in-process, using [SteelMC](https://github.com/Steel-Foundation/SteelMC). The client's protocol bytes travel through an
in-memory pipe instead of a socket. Design inspired from [PommeMC](https://github.com/PommeMC/Client)'s singleplayer process.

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
