use std::fs;

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use hao_il2cpp::Game;
use tempfile::TempDir;
use tracing::info;

const TABLE_DLL: &str = "Panda.Table.dll";

pub(crate) struct Dll {
    path: Utf8PathBuf,
    _temp: Option<TempDir>,
}

impl Dll {
    pub(crate) fn path(&self) -> &Utf8Path {
        &self.path
    }
}

pub(crate) fn resolve(pkg: &Utf8Path, directory: Option<&Utf8Path>) -> Result<Dll> {
    if let Some(directory) = directory {
        let path = directory.join(TABLE_DLL);
        if !path.is_file() {
            bail!("Panda.Table.dll not found in {directory}");
        }
        info!(path = %path, "using provided dummy DLL");
        return Ok(Dll { path, _temp: None });
    }
    generate(pkg)
}

pub(crate) fn write_dummy_dll(pkg: &Utf8Path, output: &Utf8Path) -> Result<()> {
    let dll = generate(pkg)?;
    fs::create_dir_all(output)?;
    let output = output.join(TABLE_DLL);
    fs::copy(dll.path(), &output)
        .with_context(|| format!("failed to write Panda.Table.dll to {output}"))?;
    info!(path = %output, "Panda.Table.dll written");
    Ok(())
}

fn game_file_paths(pkg: &Utf8Path) -> Result<(Utf8PathBuf, Utf8PathBuf)> {
    let data = pkg
        .parent()
        .and_then(Utf8Path::parent)
        .and_then(Utf8Path::parent)
        .context("expected meta.pkg under <game>/*_Data/StreamingAssets/container")?;
    let game = data.parent().context("game data directory has no parent")?;
    Ok((
        game.join("GameAssembly.dll"),
        data.join("il2cpp_data/Metadata/global-metadata.dat"),
    ))
}

fn generate(pkg: &Utf8Path) -> Result<Dll> {
    let pkg = pkg
        .canonicalize_utf8()
        .with_context(|| format!("failed to resolve PKG path {pkg}"))?;
    let (game_assembly, metadata) = game_file_paths(&pkg)?;
    if !game_assembly.is_file() || !metadata.is_file() {
        bail!("automatic DLL generation requires game files:\n  {game_assembly}\n  {metadata}");
    }

    info!(
        binary = %game_assembly,
        metadata = %metadata,
        "generating Panda.Table.dll with hao-il2cpp"
    );
    let game = Game::from_files(&metadata, &game_assembly)
        .with_context(|| format!("failed to read IL2CPP inputs {metadata} and {game_assembly}"))?;
    let assembly = game
        .generate()
        .context("failed to generate IL2CPP dummy assemblies")?
        .into_iter()
        .find(|assembly| assembly.file_name == TABLE_DLL)
        .context("IL2CPP metadata does not contain Panda.Table.dll")?;

    let temp = tempfile::tempdir().context("failed to create temporary DLL directory")?;
    let path = Utf8Path::from_path(temp.path())
        .context("temporary DLL directory path is not valid UTF-8")?
        .join(TABLE_DLL);
    assembly
        .module
        .write_to_path(&path)
        .with_context(|| format!("failed to write {path}"))?;

    Ok(Dll {
        path,
        _temp: Some(temp),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Args, Command};
    use clap::Parser;
    use rstest::rstest;

    fn game_pkg(root: &Utf8Path) -> Utf8PathBuf {
        let package = root.join("Game_Data/StreamingAssets/container/meta.pkg");
        fs::create_dir_all(package.parent().unwrap()).unwrap();
        fs::write(&package, []).unwrap();
        package
    }

    #[test]
    fn parses_il2cpp_paths() {
        let Command::Il2cpp(args) =
            Args::try_parse_from(["bpsr-tool", "il2cpp", "-p", "meta.pkg", "-o", "DummyDll"])
                .unwrap()
                .command
        else {
            panic!("expected il2cpp command");
        };
        assert_eq!(args.pkg, "meta.pkg");
        assert_eq!(args.output, "DummyDll");
    }

    #[test]
    fn derives_game_files_from_pkg() {
        let pkg = Utf8Path::new("C:/game/StarASIA_STEAM_Data/StreamingAssets/container/meta.pkg");
        let (assembly, metadata) = game_file_paths(pkg).unwrap();
        assert_eq!(assembly, "C:/game/GameAssembly.dll");
        assert_eq!(
            metadata,
            "C:/game/StarASIA_STEAM_Data/il2cpp_data/Metadata/global-metadata.dat"
        );
    }

    #[test]
    fn accepts_existing_dummy_dll() {
        let temp = tempfile::tempdir().unwrap();
        let directory = Utf8PathBuf::try_from(temp.path().to_owned()).unwrap();
        fs::write(directory.join("Panda.Table.dll"), []).unwrap();
        let dll = resolve(Utf8Path::new("unused"), Some(&directory)).unwrap();
        assert_eq!(dll.path(), directory.join("Panda.Table.dll"));
    }

    #[rstest]
    #[case::neither_file_exists(false, false)]
    #[case::assembly_missing(false, true)]
    #[case::metadata_missing(true, false)]
    fn reports_required_game_files(#[case] has_assembly: bool, #[case] has_metadata: bool) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path())
            .unwrap()
            .canonicalize_utf8()
            .unwrap();
        let pkg = game_pkg(&root);
        let assembly = root.join("GameAssembly.dll");
        let metadata = root
            .join("Game_Data")
            .join("il2cpp_data/Metadata/global-metadata.dat");
        if has_assembly {
            fs::write(&assembly, []).unwrap();
        }
        if has_metadata {
            fs::create_dir_all(metadata.parent().unwrap()).unwrap();
            fs::write(&metadata, []).unwrap();
        }

        let error = resolve(&pkg, None)
            .err()
            .expect("missing game inputs should fail");
        let message = format!("{error:#}");
        assert!(message.contains("automatic DLL generation requires game files"));
        assert!(message.contains(assembly.as_str()), "{message}");
        assert!(message.contains(metadata.as_str()), "{message}");
    }

    #[test]
    fn reports_unsupported_metadata_version() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let pkg = game_pkg(root);
        let metadata = root.join("Game_Data/il2cpp_data/Metadata/global-metadata.dat");
        fs::write(root.join("GameAssembly.dll"), []).unwrap();
        fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        fs::write(metadata, [0xaf, 0x1b, 0xb1, 0xfa, 30, 0, 0, 0]).unwrap();

        let error = resolve(&pkg, None)
            .err()
            .expect("unsupported metadata should fail");
        assert!(matches!(
            error.downcast_ref::<hao_il2cpp::Error>(),
            Some(hao_il2cpp::Error::UnsupportedVersion(30))
        ));
    }
}
