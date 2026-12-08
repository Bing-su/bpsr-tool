use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
};

use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use rayon::prelude::*;

enum Entry {
    Container {
        index: u16,
        offset: u32,
        length: u32,
    },
    Patch(Utf8PathBuf),
}

pub(crate) struct EntryLocation {
    pub path: Utf8PathBuf,
    pub range: Option<(u32, u32)>,
}

pub(crate) struct Package {
    root: Utf8PathBuf,
    entries: BTreeMap<u32, Entry>,
}

impl Package {
    pub fn open(meta: &Utf8Path) -> Result<Self> {
        let root = meta
            .parent()
            .context("meta.pkg has no parent directory")?
            .to_owned();
        let mut entries = read_index(&fs::read(meta)?)?;
        let patch_dir = root.join("Patch");
        if patch_dir.is_dir() {
            for item in patch_dir.read_dir_utf8()? {
                let item = item?;
                let path = item.path();
                if !item.file_type()?.is_file() {
                    continue;
                }
                if let Some(key) = path.file_stem().and_then(|s| s.parse().ok()) {
                    u32::try_from(path.metadata()?.len()).context("patch is too large")?;
                    entries.insert(key, Entry::Patch(path.to_owned()));
                }
            }
        }
        Ok(Self { root, entries })
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn read_by_key(&self, key: u32) -> Result<Option<Vec<u8>>> {
        self.entries
            .get(&key)
            .map(|entry| self.read(key, entry))
            .transpose()
    }

    #[cfg(feature = "unity")]
    pub fn locate(&self, key: u32) -> Option<EntryLocation> {
        self.entries.get(&key).map(|entry| self.location(entry))
    }

    pub fn try_for_each_entry(
        &self,
        process: impl Fn(u32, Vec<u8>) -> Result<()> + Sync,
    ) -> Result<()> {
        self.entries
            .par_iter()
            .try_for_each(|(&key, entry)| process(key, self.read(key, entry)?))
    }

    fn read(&self, key: u32, entry: &Entry) -> Result<Vec<u8>> {
        let EntryLocation { path, range } = self.location(entry);
        match range {
            None => fs::read(&path).with_context(|| format!("failed to read {path}")),
            Some((offset, length)) => read_container(&path, key, offset, length),
        }
    }

    fn location(&self, entry: &Entry) -> EntryLocation {
        match entry {
            Entry::Patch(path) => EntryLocation {
                path: path.clone(),
                range: None,
            },
            &Entry::Container {
                index,
                offset,
                length,
            } => EntryLocation {
                path: self.root.join(format!("m{index}.pkg")),
                range: Some((offset, length)),
            },
        }
    }
}

pub(crate) fn key_for_name(name: &str) -> u32 {
    name.chars().fold(5381_u32, |hash, ch| {
        hash.wrapping_mul(33).wrapping_add(ch as u32)
    })
}

fn read_index(bytes: &[u8]) -> Result<BTreeMap<u32, Entry>> {
    let mut cursor = Cursor::new(bytes);
    cursor.skip(4 * 3 + 8 + 4)?;
    let file_count = cursor.i16()?;
    if file_count < 0 {
        bail!("negative container count");
    }
    cursor.skip(file_count as usize * 16)?;

    let mut entries = BTreeMap::new();
    for _ in 0..2 {
        let count = cursor.i32()?;
        if count < 0 {
            bail!("negative entry count");
        }
        for _ in 0..count {
            let key = cursor.u32()?;
            cursor.skip(1)?;
            let entry = Entry::Container {
                index: cursor.u16()?,
                offset: nonnegative(cursor.i32()?, "entry offset")?,
                length: nonnegative(cursor.i32()?, "entry length")?,
            };
            entries.insert(key, entry);
        }
    }
    Ok(entries)
}

fn read_container(path: &Utf8Path, key: u32, offset: u32, length: u32) -> Result<Vec<u8>> {
    let mut file = File::open(path).with_context(|| format!("missing container {path}"))?;
    let end = u64::from(offset) + u64::from(length);
    if end > file.metadata()?.len() {
        bail!("entry {key} lies outside {path}");
    }
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut data = vec![0; length as usize];
    file.read_exact(&mut data)?;
    Ok(data)
}

fn nonnegative(value: i32, name: &str) -> Result<u32> {
    u32::try_from(value).with_context(|| format!("negative {name}"))
}

struct Cursor<'a> {
    remaining: &'a [u8],
}
impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { remaining: bytes }
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, remaining) = self
            .remaining
            .split_first_chunk()
            .context("truncated package index")?;
        self.remaining = remaining;
        Ok(*bytes)
    }
    fn skip(&mut self, count: usize) -> Result<()> {
        let (_, remaining) = self
            .remaining
            .split_at_checked(count)
            .context("truncated package index")?;
        self.remaining = remaining;
        Ok(())
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    type IndexRecord = (u32, u16, i32, i32);

    fn index(first: &[IndexRecord], second: &[IndexRecord]) -> Vec<u8> {
        let mut bytes = vec![0; 26];
        for records in [first, second] {
            bytes.extend(i32::try_from(records.len()).unwrap().to_le_bytes());
            for &(key, index, offset, length) in records {
                bytes.extend(key.to_le_bytes());
                bytes.push(0);
                bytes.extend(index.to_le_bytes());
                bytes.extend(offset.to_le_bytes());
                bytes.extend(length.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn hash_matches_original() {
        assert_eq!(key_for_name("AvatarShowTable.ctb"), 3_524_225_204);
    }

    #[test]
    fn reads_both_indexes_and_prefers_patch() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        fs::create_dir_all(root.join("Patch")).unwrap();
        let meta = index(
            &[(10, 0, 1, 2), (50, 0, 0, 1)],
            &[(20, 1, 0, 3), (40, 1, 3, 3), (50, 1, 6, 3)],
        );
        fs::write(root.join("meta.pkg"), meta).unwrap();
        fs::write(root.join("m0.pkg"), b"xab").unwrap();
        fs::write(root.join("m1.pkg"), b"oldtwonew").unwrap();
        fs::write(root.join("Patch/20.bin"), b"new").unwrap();
        fs::write(root.join("Patch/30.bin"), b"patch only").unwrap();

        let package = Package::open(&root.join("meta.pkg")).unwrap();
        let expected = BTreeMap::from([
            (10, b"ab".to_vec()),
            (20, b"new".to_vec()),
            (30, b"patch only".to_vec()),
            (40, b"two".to_vec()),
            (50, b"new".to_vec()),
        ]);
        for (&key, payload) in &expected {
            assert_eq!(
                package.read_by_key(key).unwrap().as_ref(),
                Some(payload),
                "key {key}"
            );
        }
        assert_eq!(package.read_by_key(99).unwrap(), None);
        assert_eq!(package.entry_count(), expected.len());

        let entries = std::sync::Mutex::new(BTreeMap::new());
        package
            .try_for_each_entry(|key, data| {
                assert!(entries.lock().unwrap().insert(key, data).is_none());
                Ok(())
            })
            .unwrap();
        assert_eq!(entries.into_inner().unwrap(), expected);
    }

    #[rstest]
    #[case::truncated_header(vec![0; 4], "truncated package index")]
    #[case::truncated_entry(index(&[(10, 0, 1, 2)], &[])[..40].to_vec(), "truncated package index")]
    #[case::negative_offset(index(&[(10, 0, -1, 2)], &[]), "negative entry offset")]
    #[case::negative_length(index(&[(10, 0, 1, -2)], &[]), "negative entry length")]
    fn rejects_invalid_index(#[case] bytes: Vec<u8>, #[case] expected: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let path = root.join("meta.pkg");
        fs::write(&path, bytes).unwrap();

        let error = Package::open(&path)
            .err()
            .expect("index should be rejected");
        assert_eq!(error.to_string(), expected);
    }

    #[rstest]
    #[case::missing(None, "missing container")]
    #[case::too_short(Some(b"xa".as_slice()), "entry 10 lies outside")]
    fn reports_unreadable_container_entry(#[case] data: Option<&[u8]>, #[case] expected: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let path = root.join("meta.pkg");
        fs::write(&path, index(&[(10, 0, 1, 2)], &[])).unwrap();
        if let Some(data) = data {
            fs::write(root.join("m0.pkg"), data).unwrap();
        }

        let error = Package::open(&path).unwrap().read_by_key(10).unwrap_err();
        assert!(error.to_string().starts_with(expected), "{error:#}");
    }
}
