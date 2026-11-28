# torch-world

Shared library that runs one offline singleplayer Minecraft world in-process, using [SteelMC](https://github.com/Steel-Foundation/SteelMC). The client's protocol bytes travel through an
in-memory pipe instead of a socket. Design inspired from [PommeMC](https://github.com/PommeMC/Client)'s singleplayer process.

## Building

SteelMC is expected beside this crate (`../SteelMC`); a release pins the public
repository by git and revision instead. The toolchain is the nightly named in
`rust-toolchain.toml`, the same one SteelMC uses.

```sh
cargo build --release
```

The build needs no Minecraft jar. SteelMC's generated source is committed, and
this crate turns on SteelMC's `external-worldgen-data` and
`external-structure-data` features, so neither the worldgen numbers nor the
structure template files are compiled in.

## Game data

The library does not ship Minecraft's data. `tw_start` takes two folders the
host extracts from the game jar, both absolute and both required:

| key | folder |
| --- | --- |
| `worldgen_data` | `data/minecraft/worldgen/`, holding `density_function/`, `noise/` and `noise_settings/` |
| `structure_data` | `data/minecraft/structure/`, the structure template files (`.nbt`) |

The worldgen files are read and checked against the digests recorded when the
library was built, before the first world starts. A missing key, a relative
path, or a missing or different worldgen file fails the world with a reason
(`tw_error`). The structure files are not read at start: the host is expected
to have verified them when it obtained them. Each one is read, and checked
against its digest, the first time its structure is placed, so the folder must
stay in place while a world runs.

## License

AGPL-3.0-or-later. See `LICENSE`.

Minecraft is a trademark of Mojang. This project is not affiliated with Mojang
or Microsoft.
