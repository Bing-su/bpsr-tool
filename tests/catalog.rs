use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};

const CATALOG: &str = "\u{feff}AddressCount:1 curpos:4\n\
    address:ui/버프 ->>>> hash:40 ->>>> bundleHash:10\n\
    Special Address Count:4 curpos:12\n\
    Special address:ui/버프 ->>>> ->>>> bundleHash:40\n\
    Special address:ui/alternate ->>>> ->>>> bundleHash:40\n\
    Special address:ui/alternate ->>>> ->>>> bundleHash:40\n\
    Special address:ui/unresolved ->>>> ->>>> bundleHash:99\n\
    DepsDictCount:2 curpos:30\n\
    bundleHash:10\n\
    \tdepCount:3\n\
    -------> bundleHash:20\n\
    -------> bundleHash:4294967295\n\
    bundleHash:20\n\
    \tdepCount:1\n\
    Addition Bundle Count:1 curpos:60\n\
    Assets_UI_Alternate.asset----->>> 20\n\
    SpriteCount:1 curpos:66\n\
    spriteAddress:30-->spriteName:버프--->atlasAddress:40\n";

fn run_catalog(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bpsr-tool"))
        .args(["catalog", "--pkg"])
        .arg(root.join("meta.pkg"))
        .args(["--output"])
        .arg(root.join("output"))
        .output()
        .unwrap()
}

fn write_inputs(root: &Path, text: &str) {
    fs::write(root.join("meta.pkg"), [0; 34]).unwrap();
    fs::create_dir_all(root.join("Patch")).unwrap();
    fs::write(root.join("Patch/64180359.bin"), text.replace('\n', "\r\n")).unwrap();
}

fn rows(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn exports_catalog_from_package_without_a_dll() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_inputs(root, CATALOG);
    let output = run_catalog(root);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let catalog = root.join("output/Catalog");
    assert_eq!(
        rows(&catalog.join("addresses.ndjson")),
        [
            json!({"address": "ui/버프", "address_hash": 40, "bundle_key": 10}),
            json!({"address": "ui/alternate", "address_hash": 40, "bundle_key": 10}),
        ]
    );
    assert_eq!(
        rows(&catalog.join("bundles.ndjson")),
        [
            json!({"bundle_key": 10, "dependencies": [20, 4_294_967_295_u32]}),
            json!({"bundle_key": 20, "dependencies": []}),
        ]
    );
    assert_eq!(
        rows(&catalog.join("sprites.ndjson")),
        [json!({"sprite_hash": 30, "sprite_name": "버프", "atlas_address_hash": 40})]
    );
}

#[test]
fn retries_without_publishing_a_truncated_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_inputs(root, CATALOG);
    assert!(run_catalog(root).status.success());
    let catalog = root.join("output/Catalog");
    let addresses = catalog.join("addresses.ndjson");
    let previous = fs::read(&addresses).unwrap();

    let edited = CATALOG.replace("ui/alternate", "ui/new");
    let truncated = edited.split_once("spriteAddress:").unwrap().0;
    write_inputs(root, truncated);
    let failed = run_catalog(root);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("expected spriteAddress:"));
    assert_eq!(fs::read(&addresses).unwrap(), previous);

    write_inputs(root, &edited);
    let retried = run_catalog(root);
    assert!(
        retried.status.success(),
        "{}",
        String::from_utf8_lossy(&retried.stderr)
    );
    assert_eq!(rows(&addresses)[1]["address"], "ui/new");
}

#[cfg(windows)]
#[test]
fn keeps_previous_catalog_when_a_consumer_has_the_bundle_file_open() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_inputs(root, CATALOG);
    assert!(run_catalog(root).status.success());
    let catalog = root.join("output/Catalog");
    let names = ["addresses.ndjson", "bundles.ndjson", "sprites.ndjson"];
    let previous = names.map(|name| fs::read(catalog.join(name)).unwrap());

    let _reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(catalog.join("bundles.ndjson"))
        .unwrap();
    write_inputs(root, &CATALOG.replace("ui/alternate", "ui/new"));
    assert!(!run_catalog(root).status.success());
    assert_eq!(
        names.map(|name| fs::read(catalog.join(name)).unwrap()),
        previous
    );
}
