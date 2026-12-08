use std::{
    collections::{HashMap, HashSet},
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

#[derive(Clone, Copy)]
pub(crate) struct Address<'a> {
    pub name: &'a str,
    pub hash: u32,
    pub bundle: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct Sprite<'a> {
    pub hash: u32,
    pub name: &'a str,
    pub atlas: u32,
}

pub(crate) struct Catalog<'a> {
    pub addresses: Vec<Address<'a>>,
    pub bundles: Vec<(u32, Vec<u32>)>,
    pub sprites: Vec<Sprite<'a>>,
}

impl<'a> Catalog<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let text = std::str::from_utf8(data).context("catalog.db.text is not UTF-8")?;
        let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
        Ok(Self {
            addresses: read_addresses(&mut lines)?,
            bundles: read_bundles(&mut lines)?,
            sprites: read_sprites(&mut lines)?,
        })
    }
}

pub(crate) fn read(package: &Package, pkg: &Utf8Path) -> Result<Vec<u8>> {
    package
        .read_by_key(key_for_name(SOURCE))?
        .with_context(|| format!("{SOURCE} is missing from {pkg}"))
}

pub(crate) fn extract(pkg: &Utf8Path, output: &Utf8Path) -> Result<()> {
    let package = Package::open(pkg).with_context(|| format!("failed to open {pkg}"))?;
    let data = read(&package, pkg)?;
    let catalog = Catalog::parse(&data)?;

    fs::create_dir_all(output)?;
    let pending = tempfile::tempdir_in(output)?;
    let next = pending.path().join("next");
    fs::create_dir(&next)?;
    write_file(&next.join(FILES[0]), |writer| {
        for Address { name, hash, bundle } in catalog.addresses {
            write_row(
                writer,
                json!({"address": name, "address_hash": hash, "bundle_key": bundle}),
            )?;
        }
        Ok(())
    })?;
    write_file(&next.join(FILES[1]), |writer| {
        for (bundle, dependencies) in catalog.bundles {
            write_row(
                writer,
                json!({"bundle_key": bundle, "dependencies": dependencies}),
            )?;
        }
        Ok(())
    })?;
    write_file(&next.join(FILES[2]), |writer| {
        for Sprite { name, hash, atlas } in catalog.sprites {
            write_row(
                writer,
                json!({"sprite_hash": hash, "sprite_name": name, "atlas_address_hash": atlas}),
            )?;
        }
        Ok(())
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

fn read_addresses<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Result<Vec<Address<'a>>> {
    let mut addresses = Vec::new();
    let mut by_hash = HashMap::new();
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
        let entry = Address {
            name: address,
            hash,
            bundle: key,
        };
        by_hash.insert(hash, entry);
        addresses.push(entry);
    }
    let alias_count = count(lines, "Special Address Count:")?;
    if alias_count == 0 {
        return Ok(addresses);
    }
    let mut seen: HashSet<_> = addresses
        .iter()
        .map(|entry| (entry.name, entry.hash, entry.bundle))
        .collect();
    for _ in 0..alias_count {
        let line = read_value(lines, "Special address:")?;
        // The dump labels the override address hash as a bundle hash.
        let (address, hash) = line
            .rsplit_once(" ->>>> ->>>> bundleHash:")
            .context("missing special address hash")?;
        let hash = hash.parse::<u32>()?;
        if let Some(entry) = by_hash.get(&hash)
            && seen.insert((address, hash, entry.bundle))
        {
            addresses.push(Address {
                name: address,
                ..*entry
            });
        }
    }
    Ok(addresses)
}

fn read_bundles<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Result<Vec<(u32, Vec<u32>)>> {
    let mut bundles = Vec::new();
    for _ in 0..count(lines, "DepsDictCount:")? {
        let key = read_value(lines, "bundleHash:")?.parse::<u32>()?;
        // The text count is one greater than the number of dependency records.
        let dependencies = count(lines, "depCount:")?
            .checked_sub(1)
            .context("depCount must be positive")?;
        let dependencies: Vec<u32> = (0..dependencies)
            .map(|_| Ok(read_value(lines, "-------> bundleHash:")?.parse()?))
            .collect::<Result<_>>()?;
        bundles.push((key, dependencies));
    }
    // These names belong to a separate catalog section between dependencies and sprites.
    for _ in 0..count(lines, "Addition Bundle Count:")? {
        lines.next().context("truncated additional bundle names")?;
    }
    Ok(bundles)
}

fn read_sprites<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Result<Vec<Sprite<'a>>> {
    let mut sprites = Vec::new();
    for _ in 0..count(lines, "SpriteCount:")? {
        let line = read_value(lines, "spriteAddress:")?;
        let (hash, sprite) = line
            .split_once("-->spriteName:")
            .context("missing sprite name")?;
        let (name, atlas) = sprite
            .rsplit_once("--->atlasAddress:")
            .context("missing atlas address hash")?;
        sprites.push(Sprite {
            name,
            hash: hash.parse()?,
            atlas: atlas.parse()?,
        });
    }
    Ok(sprites)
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

pub(crate) fn write_row(out: &mut impl Write, row: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &row)?;
    out.write_all(b"\n")?;
    Ok(())
}
