# bpsr-tool

Rust data extractor for **Blue Protocol: Star Resonance**.

It can:

- reconstruct localized ZTables from `Panda.Table.dll`
- dump protobuf descriptors
- extract Lua, UnityFS, and unknown assets from PKG containers
- export resource addresses, sprites, and bundle dependencies as NDJSON

## Usage

```bash
bpsr-tool extract --pkg <meta.pkg> --output <directory> [--dll <DummyDll>] [--all] [--asset-bundles] [--language english] [--format json-pretty]
```

| Option             | Description                                                  |
| ------------------ | ------------------------------------------------------------ |
| `--pkg`, `-p`      | Path to `meta.pkg`                                           |
| `--output`, `-o`   | Output directory (default: `extracted`)                      |
| `--dll`, `-d`      | Existing `DummyDll` directory containing `Panda.Table.dll`   |
| `--all`            | Extract all package entries in addition to localized ZTables |
| `--asset-bundles`  | Include UnityFS bundles; requires `--all`                    |
| `--language`, `-l` | ZTable language (default: `english`)                         |
| `--format`         | ZTable output format (default: `json-pretty`)                |

### ZTable output formats

| Value         | Extension | Structure                                |
| ------------- | --------- | ---------------------------------------- |
| `json-pretty` | `.json`   | Pretty-printed object keyed by table row |
| `json`        | `.json`   | Compact object keyed by table row        |
| `json-array`  | `.json`   | Compact array of table row objects       |
| `ndjson`      | `.ndjson` | One table row object per line            |

Use `--all` to extract the remaining package entries, and add
`--asset-bundles` to include UnityFS bundles.

### Resource catalog

```bash
bpsr-tool catalog --pkg <meta.pkg> [--output <directory>]
```

The command reads `catalog.db.text` from the package and writes one JSON object
per line under `Catalog/`. The output directory defaults to `extracted`.

| File               | Fields                                                         |
| ------------------ | -------------------------------------------------------------- |
| `addresses.ndjson` | `address`, `address_hash`, `bundle_key`                        |
| `sprites.ndjson`   | `sprite_hash`, `sprite_name`, `atlas_address_hash`             |
| `bundles.ndjson`   | `bundle_key`, `dependencies` (array of referenced bundle keys) |

Special addresses are exported as aliases when their address hash resolves to
a bundle. Identical alias rows are emitted once, including aliases that repeat
a standard address.

## DLL generation

When `--dll` is omitted, the tool finds `GameAssembly.dll` and
`global-metadata.dat` relative to `meta.pkg`, then generates a temporary
`Panda.Table.dll` in-process with [hao-il2cpp](https://crates.io/crates/hao-il2cpp).

```text
<game>/GameAssembly.dll
<game>/*_Data/il2cpp_data/Metadata/global-metadata.dat
<game>/*_Data/StreamingAssets/container/meta.pkg
```

Automatic generation accepts IL2CPP metadata versions 29, 31, and 39.
For other metadata versions, pass an existing dummy DLL directory with `--dll`.

To keep the generated DLL, write it to a directory with the `il2cpp`
subcommand:

```bash
bpsr-tool il2cpp --pkg <meta.pkg> --output <DummyDll>
```

## License

This is a GPL-3.0 Rust rewrite of
[PotRooms/StarResonanceTool](https://github.com/PotRooms/StarResonanceTool).
Real game files are not included.
