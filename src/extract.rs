use std::fs;

use anyhow::{Context, Result, bail};
use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use clap::ValueEnum;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use tracing::{debug, info, warn};

use crate::{
    il2cpp, metadata,
    pkg::{self, Package},
    proto,
    ztable::{self, ZtableFormat},
};

const TABLES_DIR: &str = "ZTable";
const PROTO_DIR: &str = "Proto";
const LUA_DIR: &str = "Lua";
const UNKNOWN_DIR: &str = "Unk";
const BUNDLES_DIR: &str = "Bundles";

#[derive(Clone, Debug, ValueEnum)]
#[value(rename_all = "lower")]
enum Language {
    English,
    Chinese,
    Japanese,
    TraditionalChinese,
    Korean,
    Thai,
    Indonesian,
    German,
    French,
    Spanish,
    Portuguese,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ExtractArgs {
    /// Path to the game's meta.pkg file.
    ///
    /// Usually located at:
    /// <game>/*_Data/StreamingAssets/container/meta.pkg
    ///
    /// Unless --dll is provided, this path is also used to locate
    /// <game>/GameAssembly.dll and
    /// <game>/*_Data/il2cpp_data/Metadata/global-metadata.dat.
    #[arg(long, short = 'p')]
    pkg: Utf8PathBuf,
    /// Path to an existing DummyDll directory containing Panda.Table.dll.
    ///
    /// Use this to skip automatic DLL generation from the game's IL2CPP files.
    #[arg(long, short = 'd')]
    dll: Option<Utf8PathBuf>,
    /// Directory where extracted files are written.
    ///
    /// Existing files with the same names are overwritten.
    #[arg(long, short = 'o', default_value = "extracted")]
    output: Utf8PathBuf,
    /// Extract all package entries in addition to localized ZTables.
    ///
    /// Lua files, protobuf descriptors, and unknown entries are written to
    /// separate subdirectories. UnityFS bundles still require --asset-bundles.
    #[arg(long)]
    all: bool,
    /// Include UnityFS asset bundles when extracting all entries.
    ///
    /// Requires --all. Bundles are written to the Bundles subdirectory.
    #[arg(long, requires = "all")]
    asset_bundles: bool,
    /// Language used to localize extracted ZTables.
    ///
    /// The value selects the matching <language>.bytes entry in meta.pkg.
    #[arg(short = 'l', long, default_value = "english")]
    language: Language,
    /// Output format for localized ZTables.
    #[arg(long, default_value = "json-pretty")]
    format: ZtableFormat,
}

fn output_dirs(all: bool, bundles: bool) -> &'static [&'static str] {
    match (all, bundles) {
        (_, true) => &[TABLES_DIR, PROTO_DIR, LUA_DIR, UNKNOWN_DIR, BUNDLES_DIR],
        (true, false) => &[TABLES_DIR, PROTO_DIR, LUA_DIR, UNKNOWN_DIR],
        (false, false) => &[TABLES_DIR],
    }
}

pub(crate) fn run(args: ExtractArgs) -> Result<()> {
    info!(
        pkg = %args.pkg,
        output = %args.output,
        language = ?args.language,
        format = ?args.format,
        all = args.all,
        asset_bundles = args.asset_bundles,
        "starting extraction"
    );
    if !args.pkg.is_file() {
        bail!("PKG file not found: {}", args.pkg);
    }

    info!("resolving Panda.Table.dll");
    let dll = il2cpp::resolve(&args.pkg, args.dll.as_deref())?;
    info!(path = %dll.path(), "Panda.Table.dll ready");

    let output_dirs = output_dirs(args.all, args.asset_bundles);
    debug!(?output_dirs, "creating output directories");
    for dir in output_dirs {
        fs::create_dir_all(args.output.join(dir))?;
    }

    info!("loading package index");
    let package = Package::open(&args.pkg)?;
    extract_tables(
        &package,
        dll.path(),
        &args.output.join(TABLES_DIR),
        args.language,
        args.format,
    )?;
    info!("localized ZTable extraction complete");

    if args.all {
        info!(
            entries = package.entry_count(),
            asset_bundles = args.asset_bundles,
            "extracting package entries"
        );
        extract_entries(&package, &args.output, args.asset_bundles)?;
        info!("package entry extraction complete");
    }
    info!("extraction complete");
    Ok(())
}

fn extract_tables(
    package: &Package,
    dll: &Utf8Path,
    output: &Utf8Path,
    language: Language,
    format: ZtableFormat,
) -> Result<()> {
    let language = language
        .to_possible_value()
        .context("selected language has no package name")?;
    let language = language.get_name();
    info!(language, "loading localization");
    let localization = package
        .read_by_key(pkg::key_for_name(&format!("{language}.bytes")))
        .context("failed to read localization entry")?
        .context("localization entry is missing")?;
    let localization = ztable::Localization::parse(&localization)?;
    let tables = metadata::read_tables(dll)?;

    info!(tables = tables.len(), "extracting localized ZTables");
    let progress = ProgressBar::new(tables.len() as u64);
    progress.set_style(
        ProgressStyle::with_template(
            "Extracting ZTables [{bar:40.cyan/blue}] {pos}/{len} ({elapsed_precise})",
        )?
        .progress_chars("=>-"),
    );
    let result: Result<()> = tables.into_par_iter().try_for_each(|table| {
        let key = pkg::key_for_name(&format!("{}.ctb", table.name));
        if let Some(data) = package.read_by_key(key)? {
            let value = ztable::parse(&data, &table.fields, &localization)
                .with_context(|| format!("failed to parse table {}", table.name))?;
            let path = output.join(format!("{}.{}", table.name, format.extension()));
            fs::write(path, format.serialize(&value)?)?;
        } else {
            progress.println(format!("warning: table {} ({key}) is missing", table.name));
        }
        progress.inc(1);
        Ok(())
    });
    progress.finish();
    result
}

fn extract_entries(package: &Package, output: &Utf8Path, bundles: bool) -> Result<()> {
    let bundle_dir = output.join(BUNDLES_DIR);
    let lua_dir = output.join(LUA_DIR);
    let proto_dir = output.join(PROTO_DIR);
    let unknown_dir = output.join(UNKNOWN_DIR);
    package.try_for_each_entry(|key, data| {
        if data.starts_with(b"UnityFS") {
            if bundles {
                fs::write(bundle_dir.join(format!("{key}.ab")), data)?;
            }
        } else if data.starts_with(b"\x1bLua") {
            write_lua(&lua_dir, key, data)?;
        } else {
            if data.windows(6).any(|w| w == b"proto2" || w == b"proto3")
                && let Err(error) = proto::dump(&data, &proto_dir)
            {
                warn!(key, error = %format!("{error:#}"), "invalid descriptor entry");
            }
            fs::write(unknown_dir.join(format!("{key}.bin")), data)?;
        }
        Ok(())
    })
}

fn write_lua(root: &Utf8Path, key: u32, mut data: Vec<u8>) -> Result<()> {
    const OFFSET: usize = 0x22;
    let length = usize::from(*data.get(OFFSET).context("Lua path length is missing")?);
    if length == 0 || OFFSET + length > data.len() {
        bail!("Lua entry {key} has an invalid embedded path");
    }
    let raw = std::str::from_utf8(&data[OFFSET + 1..OFFSET + length])?;
    let relative = raw
        .split_once("Standalone/container/lua/")
        .map_or(raw, |(_, path)| path);
    let mut safe = Utf8PathBuf::new();
    for component in Utf8Path::new(relative).components() {
        match component {
            Utf8Component::Normal(part) => safe.push(part),
            Utf8Component::CurDir => {}
            _ => bail!("Lua entry {key} contains an unsafe path"),
        }
    }
    if safe.as_os_str().is_empty() {
        bail!("Lua entry {key} has an empty path");
    }
    let path = root.join(format!("{safe}c"));
    fs::create_dir_all(path.parent().context("Lua output has no parent")?)?;
    data[5] = 0;
    fs::write(path, data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Args, Command};
    use clap::{Parser, error::ErrorKind};
    use rstest::rstest;

    #[rstest]
    #[case::parent("../bad.lua", "contains an unsafe path")]
    #[case::nested_parent("dir/../bad.lua", "contains an unsafe path")]
    #[case::rooted("/", "contains an unsafe path")]
    #[case::empty("", "has an empty path")]
    fn rejects_invalid_lua_output_paths(#[case] path: &str, #[case] expected: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let output = root.join("Lua");
        let mut data = vec![0; 0x23];
        data[0x22] = u8::try_from(path.len() + 1).unwrap();
        data.extend_from_slice(path.as_bytes());
        data.push(0);

        let error = write_lua(&output, 1, data).unwrap_err();
        assert_eq!(error.to_string(), format!("Lua entry 1 {expected}"));
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[rstest]
    #[case::default(&[], ZtableFormat::JsonPretty)]
    #[case::pretty(&["--format", "json-pretty"], ZtableFormat::JsonPretty)]
    #[case::compact(&["--format", "json"], ZtableFormat::Json)]
    #[case::array(&["--format", "json-array"], ZtableFormat::JsonArray)]
    #[case::ndjson(&["--format", "ndjson"], ZtableFormat::Ndjson)]
    fn parses_ztable_formats(#[case] options: &[&str], #[case] expected: ZtableFormat) {
        let argv = ["bpsr-tool", "extract", "-p", "meta.pkg"];
        let Command::Extract(args) =
            Args::try_parse_from(argv.into_iter().chain(options.iter().copied()))
                .unwrap()
                .command
        else {
            panic!("expected extract command");
        };
        assert_eq!(args.format, expected);
    }

    #[rstest]
    #[case::unknown_format(&["--format", "csv"], ErrorKind::InvalidValue, "--format")]
    #[case::bundles_without_all(&["--asset-bundles"], ErrorKind::MissingRequiredArgument, "--all")]
    fn rejects_invalid_extraction_options(
        #[case] options: &[&str],
        #[case] kind: ErrorKind,
        #[case] argument: &str,
    ) {
        let argv = ["bpsr-tool", "extract", "-p", "meta.pkg"];
        let error =
            Args::try_parse_from(argv.into_iter().chain(options.iter().copied())).unwrap_err();

        assert_eq!(error.kind(), kind);
        assert!(error.to_string().contains(argument), "{error}");
    }
}
