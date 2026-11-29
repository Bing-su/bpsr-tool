use std::{fs, path::Path, process::Command};

use hao::{
    Module,
    dotnet::{
        entries::{Entry, Method, Property, TypeDef, TypeDefOrRef},
        md::streams::tables_stream::{MethodFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, PropertySig, TypeSig},
    },
};
use prost::Message;
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use rstest::{fixture, rstest};
use tempfile::TempDir;

#[fixture]
fn extraction_inputs() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    write_dll(&root.path().join("Panda.Table.dll"));

    let mut localization = Vec::new();
    for word in [1_i32, 42, 0, 1] {
        localization.extend(word.to_le_bytes());
    }
    localization.extend(b"\x09localized");
    localization.extend([0; 8]);

    let mut table = Vec::new();
    table.extend(0_i64.to_le_bytes());
    for word in [1_i32, 0, 4] {
        table.extend(word.to_le_bytes());
    }
    table.extend(7_i64.to_le_bytes());
    table.extend(42_i32.to_le_bytes());

    let mut lua = vec![0; 0x23];
    lua[..6].copy_from_slice(b"\x1bLuaS\x99");
    let lua_path = b"Standalone/container/lua/ui/start.lua";
    lua[0x22] = u8::try_from(lua_path.len() + 1).unwrap();
    lua.extend(lua_path);
    lua.push(0);

    let proto = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("sample.proto".into()),
            package: Some("sample".into()),
            syntax: Some("proto3".into()),
            ..Default::default()
        }],
    }
    .encode_to_vec();

    // Package keys for traditionalchinese.bytes and ExampleTable.ctb.
    let entries: &[(u32, &[u8])] = &[
        (2_616_552_724, &localization),
        (1_323_653_408, &table),
        (7, b"UnityFS bundle"),
        (8, &lua),
        (9, b"unknown asset"),
        (10, &proto),
    ];
    let mut meta = vec![0; 26];
    meta.extend(i32::try_from(entries.len()).unwrap().to_le_bytes());
    let mut container = Vec::new();
    for (key, data) in entries {
        meta.extend(key.to_le_bytes());
        meta.extend([0; 3]);
        meta.extend(i32::try_from(container.len()).unwrap().to_le_bytes());
        meta.extend(i32::try_from(data.len()).unwrap().to_le_bytes());
        container.extend_from_slice(data);
    }
    meta.extend(0_i32.to_le_bytes());
    fs::write(root.path().join("meta.pkg"), meta).unwrap();
    fs::write(root.path().join("m0.pkg"), container).unwrap();
    root
}

fn write_dll(path: &Path) {
    let mut module = Module::new("Panda.Table", ModuleKind::Dll, TargetRuntime::NetFramework);
    let utility = module
        .add_static_class("Panda", "TableInitUtility")
        .unwrap();
    let loader = TypeDef::add_nested_type(
        &utility,
        TypeDef {
            flags: TypeAttributes::NestedPrivate,
            name: "<>c".into(),
            ..Default::default()
        },
    );
    let row = module
        .add_static_class("Panda", "ExampleTableBase")
        .unwrap();
    TypeDef::add_method(
        &loader,
        Method::new(
            MethodFlags::Assem | MethodFlags::Static,
            "Load",
            MethodSig::new_static(TypeSig::class(TypeDefOrRef::TypeDef(row.clone())), vec![]),
        ),
    );
    let getter = TypeDef::add_method(
        &row,
        Method::public_static("get_Name", MethodSig::new_static(TypeSig::STRING, vec![])),
    );
    row.get_mut().properties.push(Entry::new(Property {
        name: "Name".into(),
        signature: PropertySig {
            ty: TypeSig::STRING,
            ..Default::default()
        },
        getter: Some(getter),
        ..Default::default()
    }));
    module.write_to_path(path).unwrap();
}

#[rstest]
#[case::tables(&[], &["ZTable"])]
#[case::assets(&["--all"], &["Lua", "Proto", "Unk", "ZTable"])]
#[case::bundles(&["--all", "--asset-bundles"], &["Bundles", "Lua", "Proto", "Unk", "ZTable"])]
fn extracts_localized_tables_and_requested_assets(
    extraction_inputs: TempDir,
    #[case] options: &[&str],
    #[case] expected_dirs: &[&str],
) {
    let root = extraction_inputs.path();
    let output_dir = root.join("output");
    let output = Command::new(env!("CARGO_BIN_EXE_bpsr-tool"))
        .args(["extract", "--pkg"])
        .arg(root.join("meta.pkg"))
        .arg("--dll")
        .arg(root)
        .arg("--output")
        .arg(&output_dir)
        .args(["--language", "traditionalchinese", "--format", "ndjson"])
        .args(options)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut dirs: Vec<_> = fs::read_dir(&output_dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_dir());
            entry.file_name().into_string().unwrap()
        })
        .collect();
    dirs.sort();
    assert_eq!(dirs, expected_dirs);
    assert_eq!(
        fs::read(output_dir.join("ZTable/ExampleTable.ndjson")).unwrap(),
        b"{\"Name\":\"localized\"}\n",
    );
    if options.contains(&"--all") {
        assert_eq!(
            fs::read(output_dir.join("Unk/9.bin")).unwrap(),
            b"unknown asset"
        );
        assert!(!output_dir.join("Unk/7.bin").exists());
        let lua = fs::read(output_dir.join("Lua/ui/start.luac")).unwrap();
        assert_eq!(&lua[..6], b"\x1bLuaS\x00");
        assert_eq!(
            fs::read_to_string(output_dir.join("Proto/sample/sample.proto")).unwrap(),
            "syntax = \"proto3\";\n\npackage sample;\n\n",
        );
        assert!(output_dir.join("Unk/10.bin").is_file());
    }
    if options.contains(&"--asset-bundles") {
        assert_eq!(
            fs::read(output_dir.join("Bundles/7.ab")).unwrap(),
            b"UnityFS bundle"
        );
    }
}
