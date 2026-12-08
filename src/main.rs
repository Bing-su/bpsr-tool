#[cfg(feature = "unity")]
mod assets;
mod catalog;
mod extract;
mod il2cpp;
mod metadata;
mod pkg;
mod proto;
mod ztable;

use camino::Utf8PathBuf;
use clap::{Parser, Subcommand};

use extract::ExtractArgs;

#[derive(Parser, Debug)]
#[command(version, about = "Extract Blue Protocol: Star Resonance game data")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Extract localized ZTables and package entries from meta.pkg.
    Extract(ExtractArgs),
    /// Export resource addresses, sprites, and bundle dependencies from meta.pkg.
    Catalog(CatalogArgs),
    /// Extract Unity images and TextAssets listed in the resource catalog.
    #[cfg(feature = "unity")]
    Assets(assets::AssetsArgs),
    /// Generate Panda.Table.dll from the game's IL2CPP files.
    Il2cpp(Il2cppArgs),
}

#[derive(clap::Args, Debug)]
struct CatalogArgs {
    /// Path to the game's meta.pkg file.
    #[arg(long, short = 'p')]
    pkg: Utf8PathBuf,
    /// Directory in which to write Catalog/*.ndjson.
    #[arg(long, short = 'o', default_value = "extracted")]
    output: Utf8PathBuf,
}

#[derive(clap::Args, Debug)]
struct Il2cppArgs {
    /// Path to the game's meta.pkg file.
    ///
    /// Used to locate <game>/GameAssembly.dll and
    /// <game>/*_Data/il2cpp_data/Metadata/global-metadata.dat.
    #[arg(long, short = 'p')]
    pkg: Utf8PathBuf,
    /// Directory where Panda.Table.dll is written.
    ///
    /// An existing Panda.Table.dll is overwritten.
    #[arg(long, short = 'o')]
    output: Utf8PathBuf,
}

fn main() {
    tracing_subscriber::fmt().with_target(false).init();

    let result = match Args::parse().command {
        Command::Extract(args) => extract::run(args),
        Command::Catalog(args) => catalog::extract(&args.pkg, &args.output),
        #[cfg(feature = "unity")]
        Command::Assets(args) => assets::extract(args),
        Command::Il2cpp(args) => il2cpp::write_dummy_dll(&args.pkg, &args.output),
    };
    if let Err(error) = result {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}
