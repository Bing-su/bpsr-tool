use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::{self, OpenOptions},
    io::{self, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use clap::ValueEnum;
use indicatif::ProgressBar;
use serde_json::json;
use tempfile::{NamedTempFile, TempDir};
use unity_rs_core::{
    Error as UnityError,
    export::ExportOptions,
    image_export::{ImageFormat, ImageRowOrder, write_rgba_image_with_options},
    loader::AssetLoadOptions,
    serialized::ObjectReference,
    source::{Region, Source},
    studio::{Studio, StudioObject},
    texture::RgbaImage,
};

use crate::{
    catalog::{self, Address, Catalog, Sprite},
    pkg::{EntryLocation, Package, key_for_name},
};

const TEXTURE: i32 = 28;
const TEXT_ASSET: i32 = 49;
const ASSET_BUNDLE: i32 = 142;
const SPRITE: i32 = 213;
const SPRITE_ATLAS: i32 = 687_078_895;

#[derive(clap::Args, Debug)]
pub(crate) struct AssetsArgs {
    /// Path to the game's meta.pkg file.
    #[arg(long, short = 'p')]
    pkg: Utf8PathBuf,
    /// Directory for extracted Images, TextAssets, and Assets.ndjson.
    #[arg(long, short = 'o', default_value = "extracted")]
    output: Utf8PathBuf,
    /// Extract this catalog address. Repeat to select multiple assets.
    #[arg(long)]
    address: Vec<String>,
    /// Use PNG or lossless WebP for images.
    #[arg(long, default_value = "png")]
    image_format: Format,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Format {
    Png,
    Webp,
}

impl From<Format> for ImageFormat {
    fn from(value: Format) -> Self {
        match value {
            Format::Png => Self::Png,
            Format::Webp => Self::Webp,
        }
    }
}

struct Target<'a> {
    address: Option<Cow<'a, str>>,
    requested_address: Option<&'a str>,
    owner: Address<'a>,
    sprite: Option<Sprite<'a>>,
}

impl<'a> Target<'a> {
    fn address(owner: Address<'a>) -> Self {
        Self {
            address: Some(Cow::Borrowed(owner.name)),
            requested_address: None,
            owner,
            sprite: None,
        }
    }

    fn sprite(owner: Address<'a>, sprite: Sprite<'a>) -> Self {
        let candidate = format!("{}/{}", owner.name, sprite.name);
        Self {
            address: (key_for_name(&candidate) == sprite.hash).then_some(Cow::Owned(candidate)),
            requested_address: None,
            owner,
            sprite: Some(sprite),
        }
    }

    fn hash(&self) -> u32 {
        self.sprite.map_or(self.owner.hash, |sprite| sprite.hash)
    }
}

#[derive(Default)]
struct Selection<'a> {
    groups: BTreeMap<u32, Vec<Target<'a>>>,
    unresolved: Vec<Unresolved<'a>>,
}

struct Unresolved<'a> {
    address: Option<&'a str>,
    sprite: Option<Sprite<'a>>,
    error: anyhow::Error,
}

fn targets<'a>(catalog: &Catalog<'a>, selected: &'a [String]) -> Selection<'a> {
    let mut atlases = HashMap::new();
    for address in &catalog.addresses {
        // The catalog keeps the standard address ahead of aliases for the same hash.
        atlases.entry(address.hash).or_insert(*address);
    }
    let sprite_target = |sprite: Sprite<'a>| {
        let owner = atlases.get(&sprite.atlas).with_context(|| {
            format!("missing atlas {} for sprite {}", sprite.atlas, sprite.hash)
        })?;
        Ok::<_, anyhow::Error>(Target::sprite(*owner, sprite))
    };
    let mut selection = Selection::default();
    if selected.is_empty() {
        for address in &catalog.addresses {
            selection
                .groups
                .entry(address.bundle)
                .or_default()
                .push(Target::address(*address));
        }
        for sprite in &catalog.sprites {
            match sprite_target(*sprite) {
                Ok(target) => selection
                    .groups
                    .entry(target.owner.bundle)
                    .or_default()
                    .push(target),
                Err(error) => selection.unresolved.push(Unresolved {
                    address: None,
                    sprite: Some(*sprite),
                    error,
                }),
            }
        }
        return selection;
    }

    let addresses: HashMap<_, _> = catalog
        .addresses
        .iter()
        .map(|entry| (entry.name, *entry))
        .collect();
    let sprites: HashMap<_, _> = catalog
        .sprites
        .iter()
        .map(|entry| (entry.hash, *entry))
        .collect();
    let mut seen = HashSet::new();
    let mut seen_sprites = HashSet::new();
    for name in selected
        .iter()
        .map(String::as_str)
        .filter(|name| seen.insert(*name))
    {
        let target = if let Some(address) = addresses.get(name) {
            Target::address(*address)
        } else {
            let hash = key_for_name(name);
            let resolved = sprites
                .get(&hash)
                .with_context(|| format!("unknown catalog address {name}"))
                .and_then(|&sprite| {
                    let mut target = sprite_target(sprite)?;
                    let matches = match target.address.as_deref() {
                        Some(canonical) => canonical == name,
                        None => name.rsplit('/').next() == Some(sprite.name),
                    };
                    ensure!(matches, "unknown catalog address {name}");
                    target.requested_address = Some(name);
                    Ok(target)
                });
            let target = match resolved {
                Ok(target) => target,
                Err(error) => {
                    selection.unresolved.push(Unresolved {
                        address: Some(name),
                        sprite: None,
                        error,
                    });
                    continue;
                }
            };
            if !seen_sprites.insert(hash) {
                continue;
            }
            target
        };
        selection
            .groups
            .entry(target.owner.bundle)
            .or_default()
            .push(target);
    }
    selection
}

pub(crate) fn extract(args: AssetsArgs) -> Result<()> {
    let package =
        Package::open(&args.pkg).with_context(|| format!("failed to open {}", args.pkg))?;
    let data = catalog::read(&package, &args.pkg)?;
    let catalog = Catalog::parse(&data)?;
    let Selection { groups, unresolved } = targets(&catalog, &args.address);
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_cached_key(|(bundle, _)| {
        package.locate(*bundle).map(|location| {
            let offset = location.range.map_or(0, |(offset, _)| offset);
            (location.path, offset)
        })
    });
    let dependencies = catalog.bundles.into_iter().collect();
    let progress = ProgressBar::new(groups.len() as u64);
    progress.set_style(indicatif::ProgressStyle::with_template(
        "Extracting Unity bundles [{bar:40.cyan/blue}] {pos}/{len} ({elapsed_precise})",
    )?);

    let mut output = AssetOutput::open(&args.output, args.image_format.into())?;
    let source = BundleSource {
        package,
        dependencies,
        files: Arc::default(),
    };
    let mut counts = Counts::default();
    let selective = !args.address.is_empty();
    let result = (|| {
        for failure in unresolved {
            output.record(Err(&failure), None, Some(&failure.error))?;
            counts.failed += 1;
        }
        for (key, group) in groups {
            export_group(&source, &mut output, &mut counts, key, group, selective)?;
            progress.inc(1);
        }
        Ok(())
    })();
    progress.finish_and_clear();
    output.finish(result)?;
    println!(
        "Extracted {} assets, skipped {} unsupported objects, {} failed. See {}",
        counts.written,
        counts.skipped,
        counts.failed,
        args.output.join("Assets.ndjson"),
    );
    ensure!(
        counts.failed == 0,
        "{} asset extractions failed",
        counts.failed
    );
    Ok(())
}

#[derive(Default)]
struct Counts {
    written: usize,
    skipped: usize,
    failed: usize,
}

fn export_group(
    source: &BundleSource,
    output: &mut AssetOutput,
    counts: &mut Counts,
    key: u32,
    group: Vec<Target<'_>>,
    selective: bool,
) -> Result<()> {
    let mut bundle = match source.open(key, false) {
        Ok(bundle) => bundle,
        Err(error) => {
            for target in &group {
                output.failed(target, &error)?;
                counts.failed += 1;
            }
            return Ok(());
        }
    };
    let mut loaded_dependencies = false;
    for target in &group {
        let mut decoded = bundle.decode(target);
        if decoded.is_err() && !loaded_dependencies && source.has_dependencies(key) {
            loaded_dependencies = true;
            match source.open(key, true) {
                Ok(expanded) => {
                    bundle = expanded;
                    decoded = bundle.decode(target);
                }
                Err(error) => {
                    decoded = Err(error.context("failed to load bundle dependencies"));
                }
            }
        }
        match decoded {
            Ok(Some(asset)) => {
                if output.save(target, asset)? {
                    counts.written += 1;
                } else {
                    counts.failed += 1;
                }
            }
            Ok(None) if !selective => counts.skipped += 1,
            Ok(None) => {
                output.failed(
                    target,
                    &anyhow::anyhow!("Unity object has no exportable payload"),
                )?;
                counts.failed += 1;
            }
            Err(error) => {
                output.failed(target, &error)?;
                counts.failed += 1;
            }
        }
    }
    Ok(())
}

struct BundleSource {
    package: Package,
    dependencies: HashMap<u32, Vec<u32>>,
    files: Arc<PackageFiles>,
}

impl BundleSource {
    fn region(&self, key: u32) -> Result<Region> {
        let EntryLocation { path, range } = self
            .package
            .locate(key)
            .with_context(|| format!("bundle {key} is missing from the package"))?;
        let length = self
            .files
            .with_file(&path, |entry| Ok(entry.length))
            .with_context(|| format!("failed to open {path}"))?;
        let file = PackageFile {
            path,
            length,
            files: Arc::clone(&self.files),
        };
        let (offset, length) = range.map_or((0, length), |(offset, length)| {
            (u64::from(offset), u64::from(length))
        });
        Region::new(Arc::new(file), offset, length)
            .with_context(|| format!("bundle {key} is outside its package"))
    }

    fn has_dependencies(&self, key: u32) -> bool {
        self.dependencies
            .get(&key)
            .is_some_and(|deps| !deps.is_empty())
    }

    fn open(&self, key: u32, with_dependencies: bool) -> Result<Bundle> {
        let name = format!("{key}.ab");
        let primary = self.region(key)?;
        let mut options = AssetLoadOptions::default();
        // Large game bundles repeat the same preload references across many container entries.
        options.limits.maximum_container_assignments = 32_000_000;
        let studio = if with_dependencies {
            let mut keys = vec![key];
            let mut seen = HashSet::from([key]);
            let mut inputs = vec![(name.clone(), primary)];
            let mut index = 0;
            while let Some(&bundle) = keys.get(index) {
                index += 1;
                if let Some(deps) = self.dependencies.get(&bundle) {
                    keys.extend(deps.iter().copied().filter(|key| seen.insert(*key)));
                }
                if bundle != key {
                    inputs.push((format!("{bundle}.ab"), self.region(bundle)?));
                }
            }
            Studio::open_regions_with_options(inputs, options)?
        } else {
            Studio::open_region_with_options(name.clone(), primary, options)?
        };
        Bundle::new(studio, &name)
    }
}

const MAX_OPEN_PACKAGE_FILES: usize = 32;

struct OpenPackageFile {
    path: Utf8PathBuf,
    file: fs::File,
    length: u64,
}

// Unity's regions can outlive a bundle load. Only the cache owns file handles.
#[derive(Default)]
struct PackageFiles(Mutex<VecDeque<OpenPackageFile>>);

impl PackageFiles {
    fn with_file<T>(
        &self,
        path: &Utf8Path,
        operation: impl FnOnce(&mut OpenPackageFile) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut open = self
            .0
            .lock()
            .map_err(|_| io::Error::other("package file cache lock poisoned"))?;
        let entry = if let Some(index) = open.iter().position(|entry| entry.path == path) {
            open.remove(index).expect("open package file")
        } else {
            if open.len() == MAX_OPEN_PACKAGE_FILES {
                open.pop_back();
            }
            let file = fs::File::open(path)?;
            OpenPackageFile {
                path: path.to_owned(),
                length: file.metadata()?.len(),
                file,
            }
        };
        open.push_front(entry);
        operation(&mut open[0])
    }
}

struct PackageFile {
    path: Utf8PathBuf,
    length: u64,
    files: Arc<PackageFiles>,
}

impl Source for PackageFile {
    fn len(&self) -> u64 {
        self.length
    }

    fn read_exact_at(&self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        self.files.with_file(&self.path, |entry| {
            entry.file.seek(SeekFrom::Start(offset))?;
            entry.file.read_exact(output)
        })
    }
}

type Location = (usize, i64);

struct Bundle {
    studio: Studio,
    roots: HashMap<String, Vec<(usize, ObjectReference)>>,
    atlases: HashMap<u32, HashMap<String, Location>>,
    streamed_scene: bool,
}

impl Bundle {
    fn new(studio: Studio, name: &str) -> Result<Self> {
        let mut roots = HashMap::<_, Vec<_>>::new();
        let mut streamed_scene = false;
        let prefix = format!("{name}::");
        for object in studio.objects().filter(|object| {
            object.class_id() == ASSET_BUNDLE && object.source_path().starts_with(&prefix)
        }) {
            let metadata = object.read_asset_bundle(Default::default())?;
            streamed_scene |= metadata.is_streamed_scene_asset_bundle;
            for entry in metadata.container {
                let reference = (object.file_index(), entry.asset);
                roots.entry(entry.key).or_default().push(reference);
            }
        }
        Ok(Self {
            studio,
            roots,
            atlases: HashMap::new(),
            streamed_scene,
        })
    }

    fn root(
        &self,
        address: Address<'_>,
        prefer: impl Fn(i32) -> bool,
    ) -> Result<Option<StudioObject<'_>>> {
        let references = self
            .roots
            .get(&address.hash.to_string())
            .or_else(|| self.roots.get(address.name));
        let mut objects = references
            .into_iter()
            .flatten()
            .filter_map(|&(file, pointer)| self.resolve(file, pointer));
        let first = objects.next();
        // Streamed scenes and empty catalog entries can omit the exported object PPtr.
        if first.is_none()
            && (self.streamed_scene
                || references.is_some_and(|references| {
                    references.iter().all(|(_, reference)| reference.is_null())
                }))
        {
            return Ok(None);
        }
        let first = first.with_context(|| {
            if references.is_some() {
                format!("unresolved container reference for {}", address.name)
            } else {
                format!("no AssetBundle container entry for {}", address.name)
            }
        })?;
        Ok(Some(if prefer(first.class_id()) {
            first
        } else {
            objects
                .find(|object| prefer(object.class_id()))
                .unwrap_or(first)
        }))
    }

    fn resolve(&self, file: usize, reference: ObjectReference) -> Option<StudioObject<'_>> {
        let target = if reference.file_id == 0 {
            file
        } else {
            let index = usize::try_from(reference.file_id.checked_sub(1)?).ok()?;
            let source = self.studio.file(file)?;
            let external = source.externals().get(index)?;
            let name = bundle_file_name(&external.path);
            self.studio
                .files()
                .find(|file| bundle_file_name(file.path()).eq_ignore_ascii_case(name))?
                .index()
        };
        self.studio.object(target, reference.path_id)
    }

    fn atlas(&mut self, address: Address<'_>) -> Result<&HashMap<String, Location>> {
        if !self.atlases.contains_key(&address.hash) {
            let object = self
                .root(address, |class| class == SPRITE_ATLAS)?
                .with_context(|| format!("{} is not a SpriteAtlas", address.name))?;
            ensure!(
                object.class_id() == SPRITE_ATLAS,
                "{} is not a SpriteAtlas",
                address.name
            );
            let atlas = object.read_sprite_atlas(Default::default())?;
            let mut sprites = HashMap::new();
            for reference in atlas.packed_sprites {
                if let Some(sprite) = self.resolve(object.file_index(), reference)
                    && sprite.class_id() == SPRITE
                    && let Some(name) = sprite.name()
                {
                    let location = (sprite.file_index(), sprite.path_id());
                    // Unity GetSprite uses the first packed sprite with a matching name.
                    sprites.entry(name.to_owned()).or_insert(location);
                }
            }
            self.atlases.insert(address.hash, sprites);
        }
        Ok(&self.atlases[&address.hash])
    }

    fn decode(&mut self, target: &Target<'_>) -> Result<Option<Decoded>> {
        let object = if let Some(sprite) = target.sprite {
            let &(file, path_id) =
                self.atlas(target.owner)?
                    .get(sprite.name)
                    .with_context(|| {
                        format!(
                            "sprite {} is missing from {}",
                            sprite.name, target.owner.name
                        )
                    })?;
            self.studio
                .object(file, path_id)
                .context("sprite object is missing")?
        } else {
            let Some(object) = self.root(target.owner, |class| {
                matches!(class, TEXTURE | SPRITE | TEXT_ASSET)
            })?
            else {
                return Ok(None);
            };
            object
        };
        Ok(match object.class_id() {
            TEXTURE => match object.decode_texture_mip(0, Default::default()) {
                Ok(image) => Some(Decoded::Image(image, ImageRowOrder::UnityDecoded)),
                // unity-rs reports runtime-populated font atlases as unsupported empty textures.
                Err(UnityError::Unsupported(message))
                    if message.starts_with("Texture2D ")
                        && message.ends_with(" carries no image data") =>
                {
                    None
                }
                Err(error) => return Err(error.into()),
            },
            SPRITE => Some(Decoded::Image(
                object.decode_sprite(Default::default(), Default::default())?,
                ImageRowOrder::Display,
            )),
            TEXT_ASSET => Some(Decoded::Text(
                object.read_text_bytes(ExportOptions::default().maximum_text_asset_bytes)?,
            )),
            _ => None,
        })
    }
}

fn bundle_file_name(path: &str) -> &str {
    let path = path.rsplit_once("::").map_or(path, |(_, path)| path);
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

enum Decoded {
    Image(RgbaImage, ImageRowOrder),
    Text(Vec<u8>),
}

struct AssetOutput {
    root: Utf8PathBuf,
    format: ImageFormat,
    manifest: BufWriter<NamedTempFile>,
    directories: HashSet<Utf8PathBuf>,
    paths: HashSet<String>,
    changes: AssetChanges,
    _lock: fs::File,
}

struct AssetChanges {
    files: Vec<AssetChange>,
    directories: Vec<Utf8PathBuf>,
    pending: TempDir,
}

struct AssetChange {
    path: Utf8PathBuf,
    backup: Option<PathBuf>,
    written: bool,
}

impl AssetChange {
    fn restore(&self) -> Result<()> {
        let result = match &self.backup {
            Some(backup) => fs::rename(backup, &self.path),
            None if self.written => fs::remove_file(&self.path),
            None => return Ok(()),
        };
        result.with_context(|| format!("failed to restore {}", self.path))
    }
}

impl AssetChanges {
    fn back_up(&mut self, path: Utf8PathBuf) -> Result<&mut AssetChange> {
        let backup = match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                ensure!(!metadata.is_dir(), "{path} is a directory");
                let backup = self.pending.path().join(self.files.len().to_string());
                fs::rename(&path, &backup).with_context(|| format!("failed to back up {path}"))?;
                Some(backup)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("failed to inspect {path}")),
        };
        self.files.push(AssetChange {
            path,
            backup,
            written: false,
        });
        Ok(self.files.last_mut().expect("asset change just recorded"))
    }

    fn rollback(self, error: anyhow::Error) -> anyhow::Error {
        // Restore all paths even if an external change prevents one of the restores.
        let mut failure = None;
        for change in self.files.iter().rev() {
            if let Err(error) = change.restore() {
                failure.get_or_insert(error);
            }
        }
        for directory in self.directories.iter().rev() {
            if let Err(error) = fs::remove_dir(directory)
                && !matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                )
            {
                failure.get_or_insert_with(|| {
                    anyhow::Error::from(error).context(format!("failed to remove {directory}"))
                });
            }
        }
        match failure {
            None => error,
            Some(failure) => {
                let recovery = self.pending.keep();
                error.context(format!(
                    "could not roll back asset output ({failure:#}). Recovery files are in {}",
                    recovery.display()
                ))
            }
        }
    }
}

impl AssetOutput {
    fn open(root: &Utf8Path, format: ImageFormat) -> Result<Self> {
        fs::create_dir_all(root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".assets.lock"))?;
        lock.lock().context("failed to lock asset output")?;
        let pending = tempfile::tempdir_in(root)?;
        let manifest = BufWriter::new(NamedTempFile::new_in(pending.path())?);
        Ok(Self {
            root: root.to_owned(),
            format,
            manifest,
            directories: HashSet::from([Utf8PathBuf::new()]),
            paths: HashSet::new(),
            changes: AssetChanges {
                files: Vec::new(),
                directories: Vec::new(),
                pending,
            },
            _lock: lock,
        })
    }

    fn directory(&mut self, relative: &Utf8Path) -> Result<()> {
        if self.directories.contains(relative) {
            return Ok(());
        }
        self.directory(relative.parent().context("missing asset output parent")?)?;
        let path = self.root.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => ensure!(metadata.is_dir(), "{path} is not a regular directory"),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&path)?;
                self.changes.directories.push(path);
            }
            Err(error) => return Err(error).with_context(|| format!("failed to inspect {path}")),
        }
        self.directories.insert(relative.to_owned());
        Ok(())
    }

    fn save(&mut self, target: &Target<'_>, asset: Decoded) -> Result<bool> {
        let previous = self.changes.files.len();
        match self.write_asset(target, asset) {
            Ok(relative) => {
                self.record(Ok(target), Some(&relative), None)?;
                Ok(true)
            }
            Err(error) => {
                if let Some(change) = self.changes.files.get(previous) {
                    change
                        .restore()
                        .with_context(|| format!("failed to roll back asset write ({error:#})"))?;
                    self.changes.files.pop();
                }
                self.failed(target, &error)?;
                Ok(false)
            }
        }
    }

    fn write_asset(&mut self, target: &Target<'_>, asset: Decoded) -> Result<Utf8PathBuf> {
        let (root, extension) = match asset {
            Decoded::Image(..) => ("Images", self.format.extension()),
            Decoded::Text(_) => ("TextAssets", ""),
        };
        let relative = output_path(target, root, extension);
        let output_key = relative.as_str().to_lowercase();
        ensure!(
            !self.paths.contains(&output_key),
            "duplicate output path {relative}"
        );
        let parent = relative.parent().context("missing asset output parent")?;
        self.directory(parent)?;
        let mut file = NamedTempFile::new_in(self.root.join(parent))?;
        match asset {
            Decoded::Image(image, order) => {
                let mut writer = BufWriter::new(file.as_file_mut());
                write_rgba_image_with_options(
                    &image,
                    self.format,
                    order,
                    &Default::default(),
                    &mut writer,
                )?;
                writer.flush()?;
            }
            Decoded::Text(bytes) => file.write_all(&bytes)?,
        }
        let change = self.changes.back_up(self.root.join(&relative))?;
        file.persist(&change.path)
            .map_err(|error| error.error)
            .with_context(|| format!("failed to write {}", change.path))?;
        change.written = true;
        self.paths.insert(output_key);
        Ok(relative)
    }

    fn failed(&mut self, target: &Target<'_>, error: &anyhow::Error) -> Result<()> {
        self.record(Ok(target), None, Some(error))
    }

    fn record(
        &mut self,
        request: Result<&Target<'_>, &Unresolved<'_>>,
        path: Option<&Utf8Path>,
        error: Option<&anyhow::Error>,
    ) -> Result<()> {
        let target = request.ok();
        let unresolved = request.err();
        let address = target
            .and_then(|target| target.requested_address.or(target.address.as_deref()))
            .or_else(|| unresolved.and_then(|failure| failure.address));
        let sprite = target
            .and_then(|target| target.sprite)
            .or_else(|| unresolved.and_then(|failure| failure.sprite));
        catalog::write_row(
            &mut self.manifest,
            json!({
                "address": address,
                "address_hash": target.map(Target::hash).or_else(|| sprite.map(|sprite| sprite.hash)),
                "bundle_key": target.map(|target| target.owner.bundle),
                "atlas_address": target.filter(|_| sprite.is_some()).map(|target| target.owner.name),
                "sprite_name": sprite.map(|sprite| sprite.name),
                "path": path.map(Utf8Path::as_str),
                "error": error.map(|error| format!("{error:#}")),
            }),
        )
    }

    fn finish(self, result: Result<()>) -> Result<()> {
        let manifest = self.root.join("Assets.ndjson");
        // Consume the writer before closing the staging directory on either path.
        let writer = self.manifest;
        let result = result.and_then(move |()| {
            let file = writer.into_inner().map_err(|error| error.into_error())?;
            file.persist(&manifest)
                .map_err(|error| error.error)
                .with_context(|| format!("failed to publish {manifest}"))?;
            Ok(())
        });
        result.map_err(|error| self.changes.rollback(error))
    }
}

fn output_path(target: &Target<'_>, root: &str, extension: &str) -> Utf8PathBuf {
    if let Some(address) = target.address.as_deref()
        && address.split('/').all(safe_component)
        && !["by-sprite-hash", "by-address-hash"]
            .iter()
            .any(|reserved| {
                address
                    .split('/')
                    .next()
                    .is_some_and(|first| first.eq_ignore_ascii_case(reserved))
            })
    {
        return Utf8PathBuf::from(format!("{root}/{address}{extension}"));
    }
    let fallback = if target.sprite.is_some() {
        "by-sprite-hash"
    } else {
        "by-address-hash"
    };
    Utf8PathBuf::from(format!("{root}/{fallback}/{}{extension}", target.hash()))
}

fn safe_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(|ch: char| {
            ch.is_control() || ['\\', ':', '<', '>', '"', '|', '?', '*'].contains(&ch)
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_null_container_references_and_reports_unresolved_objects() {
        let address = Address {
            name: "empty",
            hash: 9,
            bundle: 1,
        };
        let mut bundle = Bundle::new(Studio::from_collection(Default::default()), "1.ab").unwrap();
        let null = ObjectReference {
            file_id: 0,
            path_id: 0,
        };
        let unresolved = ObjectReference {
            file_id: 0,
            path_id: 42,
        };

        bundle.roots.insert("9".into(), vec![(0, null)]);
        assert!(bundle.root(address, |_| true).unwrap().is_none());

        bundle
            .roots
            .insert("9".into(), vec![(0, null), (0, unresolved)]);
        assert!(bundle.root(address, |_| true).is_err());
    }

    #[test]
    fn selects_only_requested_addresses_and_keeps_sprite_output_paths() {
        let icon = Address {
            name: "item",
            hash: 9,
            bundle: 1,
        };
        let atlas = Address {
            name: "ui/atlas/sample",
            hash: 12,
            bundle: 2,
        };
        let sprite_name = "icon";
        let sprite_hash = key_for_name("ui/atlas/sample/icon");
        let alternate_hash = key_for_name("legacy/another");
        let catalog = Catalog {
            addresses: vec![icon, atlas],
            bundles: Vec::new(),
            sprites: vec![
                Sprite {
                    name: sprite_name,
                    hash: sprite_hash,
                    atlas: atlas.hash,
                },
                Sprite {
                    name: "another",
                    hash: alternate_hash,
                    atlas: atlas.hash,
                },
            ],
        };
        let all = targets(&catalog, &[]).groups;
        assert_eq!(all.values().map(Vec::len).sum::<usize>(), 4);

        let requested = [
            "legacy/another".into(),
            "legacy/another".into(),
            "missing".into(),
            "missing".into(),
            "ui/atlas/sample/icon".into(),
        ];
        let Selection {
            groups: selected,
            unresolved,
        } = targets(&catalog, &requested);
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].address, Some("missing"));
        assert_eq!(
            unresolved[0].error.to_string(),
            "unknown catalog address missing"
        );
        assert_eq!(selected.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(selected[&2].len(), 2);
        assert_eq!(
            output_path(&selected[&2][0], "Images", ".webp"),
            format!("Images/by-sprite-hash/{alternate_hash}.webp")
        );
        assert_eq!(
            output_path(&selected[&2][0], "Images", ".webp"),
            output_path(&all[&2][2], "Images", ".webp"),
        );
        assert_eq!(
            output_path(&selected[&2][1], "Images", ".png"),
            "Images/ui/atlas/sample/icon.png"
        );
    }

    #[test]
    fn rejects_sprite_address_collision_without_losing_the_valid_request() {
        let name = "ui/atlas/weaponhero/new/common_icon03";
        let collision = "ui/atlas/weaponhero/new/dNmmon_icon03";
        let atlas = Address {
            name: "ui/atlas/weaponhero",
            hash: 12,
            bundle: 2,
        };
        assert_eq!(key_for_name(name), key_for_name(collision));
        let catalog = Catalog {
            addresses: vec![atlas],
            bundles: Vec::new(),
            sprites: vec![Sprite {
                name: "common_icon03",
                hash: key_for_name(name),
                atlas: atlas.hash,
            }],
        };
        let requested = [collision.into(), name.into()];
        let selected = targets(&catalog, &requested);
        assert_eq!(selected.unresolved.len(), 1);
        assert_eq!(selected.unresolved[0].address, Some(collision));
        assert_eq!(selected.groups[&2].len(), 1);
        assert_eq!(selected.groups[&2][0].requested_address, Some(name));
    }

    #[test]
    fn keeps_bulk_targets_when_a_sprite_atlas_is_missing() {
        let icon = Address {
            name: "item",
            hash: 9,
            bundle: 1,
        };
        let catalog = Catalog {
            addresses: vec![icon],
            bundles: Vec::new(),
            sprites: vec![Sprite {
                name: "orphan",
                hash: 30,
                atlas: 99,
            }],
        };
        let selected = targets(&catalog, &[]);
        assert_eq!(selected.groups[&1].len(), 1);
        assert_eq!(selected.unresolved.len(), 1);
        assert_eq!(selected.unresolved[0].sprite.unwrap().hash, 30);
    }

    #[test]
    fn evicts_package_files_with_live_regions() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let files = Arc::new(PackageFiles::default());
        let regions: Vec<_> = (0..=MAX_OPEN_PACKAGE_FILES)
            .map(|index| {
                let path = root.join(format!("m{index}.pkg"));
                fs::write(&path, [0, index as u8]).unwrap();
                let length = files.with_file(&path, |entry| Ok(entry.length)).unwrap();
                let file = PackageFile {
                    path,
                    length,
                    files: Arc::clone(&files),
                };
                Region::new(Arc::new(file), 1, 1).unwrap()
            })
            .collect();

        {
            let open = files.0.lock().unwrap();
            assert_eq!(open.len(), MAX_OPEN_PACKAGE_FILES);
            assert!(!open.iter().any(|entry| entry.path == root.join("m0.pkg")));
        }
        let mut byte = [255];
        regions[0].read_exact_at(0, &mut byte).unwrap();
        assert_eq!(byte, [0]);
        assert_eq!(files.0.lock().unwrap().len(), MAX_OPEN_PACKAGE_FILES);
    }

    #[test]
    fn restores_replaced_files_and_removes_new_files_if_manifest_publication_fails() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let manifest = root.join("Assets.ndjson");
        fs::create_dir(&manifest).unwrap();
        let existing = root.join("TextAssets/existing");
        fs::create_dir(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"old").unwrap();
        let unrelated = root.join("TextAssets/unrelated");
        fs::write(&unrelated, b"keep").unwrap();

        let mut output = AssetOutput::open(root, ImageFormat::Png).unwrap();
        let pending = output.changes.pending.path().to_owned();
        for (name, hash) in [("existing", 1), ("new/nested", 2)] {
            let target = Target::address(Address {
                name,
                hash,
                bundle: 10,
            });
            assert!(
                output
                    .save(&target, Decoded::Text(b"new".to_vec()))
                    .unwrap()
            );
        }

        let error = output.finish(Ok(())).unwrap_err();
        assert!(error.to_string().contains("failed to publish"));
        assert!(manifest.is_dir());
        assert_eq!(fs::read(existing).unwrap(), b"old");
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        assert!(!root.join("TextAssets/new").exists());
        assert!(!pending.exists());
    }

    #[test]
    fn unsafe_addresses_use_hash_paths() {
        for name in [
            "../escape",
            "/rooted",
            "C:/escaped",
            "a/CON.txt",
            "a/b\\escape",
        ] {
            let target = Target::address(Address {
                name,
                hash: 9,
                bundle: 1,
            });
            assert_eq!(
                output_path(&target, "TextAssets", ""),
                "TextAssets/by-address-hash/9"
            );
        }
    }
}
