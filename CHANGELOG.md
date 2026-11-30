## [0.6.0] - 2026-11-30

### 🚜 Refactor

- Replace Il2CppInspectorRedux with hao-il2cpp
- Read Panda.Table metadata with hao
- Separate extraction from package internals
- Simplify ZTable pool decoding
- Isolate table loader discovery
- Streamline protobuf rendering

### 🧪 Testing

- Cover extraction through the CLI

### ⚙️ Miscellaneous Tasks

- Update dependencies
- Ignore generated game files archive
- Update dependencies
- Add Intel macOS and ARM Windows release builds
- Update hao-il2cpp to 0.0.7
- Release v0.6.0

## [0.5.0] - 2026-10-02

### 🚀 Features

- Add JSON array output format

### 🐛 Bug Fixes

- Remove tracing env filter

### 🧪 Testing

- Parameterize tests

### ⚙️ Miscellaneous Tasks

- Update deps
- Update deps
- Release v0.5.0

## [0.4.0] - 2026-08-04

### 🚀 Features

- Add configurable ZTable output formats

### 🐛 Bug Fixes

- Don't inject 'Key' field into ndjson format

### ⚙️ Miscellaneous Tasks

- Release v0.4.0

## [0.3.0] - 2026-08-01

### 🚀 Features

- [**breaking**] Add subcommands for extraction and IL2CPP DLL generation

### ⚙️ Miscellaneous Tasks

- V0.3.0

## [0.2.0] - 2026-07-29

### 🚀 Features

- Add archive game file script
- Logging

### 🐛 Bug Fixes

- Use IL2CppInspectorRedux Legacy CLI

### 📚 Documentation

- Expand README usage and DLL generation guidance

### ⚙️ Miscellaneous Tasks

- V0.2.0

## [0.1.3] - 2026-07-24

### 🐛 Bug Fixes

- Archive release binaries from their target directory

### ⚙️ Miscellaneous Tasks

- V0.1.3

## [0.1.2] - 2026-07-23

### 🐛 Bug Fixes

- Create only the requested extraction directories

### ⚙️ Miscellaneous Tasks

- Build Linux releases against musl
- V0.1.2

## [0.1.1] - 2026-07-23

### 🐛 Bug Fixes

- Improve CLI help text.
- Extract package entries in parallel

### ⚙️ Miscellaneous Tasks

- Refactor release actions
- V0.1.1

## [0.1.0] - 2026-07-23

### 🚀 Features

- Initial implementation
- Add localization language support and robust metadata handling
- Integrate automatic Panda.Table.dll generation via embedded Il2CppInspectorRedux and adjust metadata flow
- Set default output to extracted and enhance pkg arg help text
- Parallelize ZTable extraction with progress reporting

### ⚙️ Miscellaneous Tasks

- Add hk configuration
- Add release workflow, git cliff config
- Attest and upload release artifacts
- Add lint workflow and Dependabot updates
- Configure oxfmt to format only json, yaml, markdown
- V0.1.0
