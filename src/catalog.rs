use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufWriter, ErrorKind, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use camino::Utf8Path;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::pkg::{Package, key_for_name};

const SOURCE: &str = "catalog.db.text";
const FILES: [&str; 3] = ["addresses.ndjson", "bundles.ndjson", "sprites.ndjson"];

pub(crate) fn extract(pkg: &Utf8Path, output: &Utf8Path) -> Result<()> {
    let package = Package::open(pkg).with_context(|| format!("failed to open {pkg}"))?;
    let data = package
        .read_by_key(key_for_name(SOURCE))?
        .with_context(|| format!("{SOURCE} is missing from {pkg}"))?;
    let text = std::str::from_utf8(&data).context("catalog.db.text is not UTF-8")?;

    fs::create_dir_all(output)?;
    let pending = tempfile::tempdir_in(output)?;
    let next = pending.path().join("next");
    fs::create_dir(&next)?;
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    write_file(&next.join(FILES[0]), |writer| {
        write_addresses(&mut lines, writer)
    })?;
    write_file(&next.join(FILES[1]), |writer| {
        write_bundles(&mut lines, writer)
    })?;
    write_file(&next.join(FILES[2]), |writer| {
        write_sprites(&mut lines, writer)
    })?;

    publish(output, pending, &next)
}

fn publish(output: &Utf8Path, pending: TempDir, next: &Path) -> Result<()> {
    // Keep the lock file in place so concurrent publishers always lock the same file.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(output.join(".catalog.lock"))?;
    lock.lock()
        .with_context(|| format!("failed to lock catalog output in {output}"))?;

    let catalog = output.join("Catalog");
    match fs::metadata(&catalog) {
        Ok(metadata) => ensure!(metadata.is_dir(), "{catalog} is not a directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return fs::rename(next, &catalog)
                .with_context(|| format!("failed to publish {catalog}"));
        }
        Err(error) => return Err(error).with_context(|| format!("failed to inspect {catalog}")),
    }

    let previous = pending.path().join("previous");
    fs::create_dir(&previous)?;
    let mut saved = Vec::new();
    let mut published = Vec::new();
    let result = (|| -> Result<()> {
        // Move the previous set aside before publishing any file from the new set.
        for name in FILES {
            let path = catalog.join(name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    ensure!(metadata.is_file(), "{path} is not a regular file");
                    fs::rename(&path, previous.join(name))
                        .with_context(|| format!("failed to back up {path}"))?;
                    saved.push(name);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("failed to inspect {path}"));
                }
            }
        }
        for name in FILES {
            let path = catalog.join(name);
            fs::rename(next.join(name), &path)
                .with_context(|| format!("failed to publish {path}"))?;
            published.push(name);
        }
        Ok(())
    })();

    if let Err(error) = result {
        let restored = (|| -> std::io::Result<()> {
            for name in published {
                fs::remove_file(catalog.join(name))?;
            }
            for name in saved {
                fs::rename(previous.join(name), catalog.join(name))?;
            }
            Ok(())
        })();
        if let Err(restore_error) = restored {
            let recovery = pending.keep();
            return Err(error.context(format!(
                "failed to restore the previous catalog ({restore_error}). Remaining backups are in {}",
                recovery.join("previous").display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

fn write_addresses<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    out: &mut impl Write,
) -> Result<()> {
    let mut addresses = HashMap::new();
    for _ in 0..count(lines, "AddressCount:")? {
        let line = read_value(lines, "address:")?;
        let (address, ids) = line
            .rsplit_once(" ->>>> hash:")
            .context("missing address hash")?;
        let (hash, key) = ids
            .split_once(" ->>>> bundleHash:")
            .context("missing bundle key")?;
        let hash = hash.parse::<u32>()?;
        let key = key.parse::<u32>()?;
        addresses.insert(hash, (address, key));
        write_row(
            out,
            json!({
                "address": address,
                "address_hash": hash,
                "bundle_key": key,
            }),
        )?;
    }
    for _ in 0..count(lines, "Special Address Count:")? {
        let line = read_value(lines, "Special address:")?;
        // The dump labels the override address hash as a bundle hash.
        let (address, hash) = line
            .rsplit_once(" ->>>> ->>>> bundleHash:")
            .context("missing special address hash")?;
        let hash = hash.parse::<u32>()?;
        if let Some(&(registered_address, key)) = addresses.get(&hash)
            && registered_address != address
        {
            write_row(
                out,
                json!({
                    "address": address,
                    "address_hash": hash,
                    "bundle_key": key,
                }),
            )?;
        }
    }
    Ok(())
}

fn write_bundles<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    out: &mut impl Write,
) -> Result<()> {
    for _ in 0..count(lines, "DepsDictCount:")? {
        let key = read_value(lines, "bundleHash:")?.parse::<u32>()?;
        // The text count is one greater than the number of dependency records.
        let dependencies = count(lines, "depCount:")?
            .checked_sub(1)
            .context("depCount must be positive")?;
        let dependencies: Vec<u32> = (0..dependencies)
            .map(|_| Ok(read_value(lines, "-------> bundleHash:")?.parse()?))
            .collect::<Result<_>>()?;
        write_row(
            out,
            json!({"bundle_key": key, "dependencies": dependencies}),
        )?;
    }
    // These names belong to a separate catalog section between dependencies and sprites.
    for _ in 0..count(lines, "Addition Bundle Count:")? {
        lines.next().context("truncated additional bundle names")?;
    }
    Ok(())
}

fn write_sprites<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    out: &mut impl Write,
) -> Result<()> {
    for _ in 0..count(lines, "SpriteCount:")? {
        let line = read_value(lines, "spriteAddress:")?;
        let (hash, sprite) = line
            .split_once("-->spriteName:")
            .context("missing sprite name")?;
        let (name, atlas) = sprite
            .rsplit_once("--->atlasAddress:")
            .context("missing atlas address hash")?;
        write_row(
            out,
            json!({
                "sprite_hash": hash.parse::<u32>()?,
                "sprite_name": name,
                "atlas_address_hash": atlas.parse::<u32>()?,
            }),
        )?;
    }
    Ok(())
}

fn count<'a>(lines: &mut impl Iterator<Item = &'a str>, prefix: &str) -> Result<usize> {
    let value = read_value(lines, prefix)?;
    let (number, _) = value.split_once(" curpos:").unwrap_or((value, ""));
    number
        .parse()
        .with_context(|| format!("invalid {prefix} count"))
}

fn read_value<'a>(lines: &mut impl Iterator<Item = &'a str>, prefix: &str) -> Result<&'a str> {
    lines
        .next()
        .and_then(|line| line.strip_prefix(prefix))
        .with_context(|| format!("expected {prefix} in {SOURCE}"))
}

fn write_file(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> Result<()>) -> Result<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    write(&mut writer).with_context(|| format!("failed to export {}", path.display()))?;
    writer.flush()?;
    Ok(())
}

fn write_row(out: &mut impl Write, row: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &row)?;
    out.write_all(b"\n")?;
    Ok(())
}
