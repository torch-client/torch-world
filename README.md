# torch-world

Shared library that runs one offline singleplayer Minecraft world in-process, using [SteelMC](https://github.com/Steel-Foundation/SteelMC). The client's protocol bytes travel through an
in-memory pipe instead of a socket. Design inspired from [PommeMC](https://github.com/PommeMC/Client)'s singleplayer process.

## Building

SteelMC is expected beside this crate (`../SteelMC`); a release pins the public
repository by git and revision instead.

```sh
cargo build --release
```

## License

AGPL-3.0-or-later. See `LICENSE`.

Minecraft is a trademark of Mojang. This project is not affiliated with Mojang
or Microsoft.
