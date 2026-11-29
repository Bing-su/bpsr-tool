use std::{collections::BTreeSet, fs};

use anyhow::{Context, Result, bail};
use camino::{Utf8Component, Utf8Path};
use prost::Message;
use prost_types::{
    DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
    FileDescriptorSet, ServiceDescriptorProto,
    field_descriptor_proto::{Label, Type},
};

pub(crate) fn dump(bytes: &[u8], root: &Utf8Path) -> Result<()> {
    let set = FileDescriptorSet::decode(bytes)?;
    let names: BTreeSet<_> = set
        .file
        .iter()
        .filter_map(|file| file.name.as_deref())
        .collect();
    for file in &set.file {
        for dependency in &file.dependency {
            if !names.contains(dependency.as_str()) && !dependency.starts_with("google/protobuf/") {
                bail!("missing protobuf dependency {dependency}");
            }
        }
    }
    for file in &set.file {
        let name = file
            .name
            .as_deref()
            .context("descriptor has no file name")?;
        let relative = safe_proto_path(name)?;
        let package = file.package().split('.').filter(|part| !part.is_empty());
        let package: Vec<_> = if file.package().starts_with("google.protobuf") {
            package.skip(2).collect()
        } else {
            package.collect()
        };
        if package.iter().any(|part| !is_safe_component(part)) {
            bail!("unsafe protobuf package {}", file.package());
        }
        let path = package
            .into_iter()
            .fold(root.to_owned(), |path, part| path.join(part))
            .join(relative);
        fs::create_dir_all(path.parent().context("proto output has no parent")?)?;
        fs::write(path, format_file(file))?;
    }
    Ok(())
}

fn safe_proto_path(name: &str) -> Result<&Utf8Path> {
    let path = Utf8Path::new(name);
    if path
        .components()
        .all(|part| matches!(part, Utf8Component::Normal(_)))
    {
        Ok(path)
    } else {
        bail!("unsafe proto file name {name}")
    }
}

fn is_safe_component(value: &str) -> bool {
    !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\\'])
}

fn format_file(file: &FileDescriptorProto) -> String {
    let mut out = String::new();
    line(&mut out, 0, &format!("syntax = {:?};\n", file.syntax()));
    if !file.package().is_empty() {
        line(&mut out, 0, &format!("package {};\n", file.package()));
    }
    for (index, dependency) in file.dependency.iter().enumerate() {
        let modifier = if file.public_dependency.contains(&(index as i32)) {
            "public "
        } else if file.weak_dependency.contains(&(index as i32)) {
            "weak "
        } else {
            ""
        };
        line(&mut out, 0, &format!("import {modifier}{dependency:?};"));
    }
    if !file.dependency.is_empty() {
        out.push('\n');
    }
    for item in &file.enum_type {
        format_enum(&mut out, item, 0);
    }
    format_extensions(&mut out, file, &file.extension, 0);
    for item in &file.message_type {
        format_message(&mut out, file, item, 0);
    }
    for item in &file.service {
        format_service(&mut out, item);
    }
    out
}

fn format_enum(out: &mut String, item: &EnumDescriptorProto, indent: usize) {
    line(out, indent, &format!("enum {} {{", item.name()));
    for value in &item.value {
        line(
            out,
            indent + 1,
            &format!("{} = {};", value.name(), value.number()),
        );
    }
    line(out, indent, "}\n");
}

fn format_message(
    out: &mut String,
    file: &FileDescriptorProto,
    item: &DescriptorProto,
    indent: usize,
) {
    line(out, indent, &format!("message {} {{", item.name()));
    for nested in &item.enum_type {
        format_enum(out, nested, indent + 1);
    }
    for nested in item
        .nested_type
        .iter()
        .filter(|nested| !is_map_entry(nested))
    {
        format_message(out, file, nested, indent + 1);
    }
    format_extensions(out, file, &item.extension, indent + 1);
    for (index, oneof) in item.oneof_decl.iter().enumerate() {
        line(out, indent + 1, &format!("oneof {} {{", oneof.name()));
        for field in item
            .field
            .iter()
            .filter(|field| field.oneof_index == Some(index as i32))
        {
            line(out, indent + 2, &format_field(file, field, false));
        }
        line(out, indent + 1, "}");
    }
    for field in item
        .field
        .iter()
        .filter(|field| field.oneof_index.is_none())
    {
        line(out, indent + 1, &format_field(file, field, true));
    }
    for range in &item.extension_range {
        let end = if range.end() >= 536_870_911 {
            "max".to_owned()
        } else {
            (range.end() - 1).to_string()
        };
        line(
            out,
            indent + 1,
            &format!("extensions {} to {end};", range.start()),
        );
    }
    line(out, indent, "}\n");
}

fn format_field(
    file: &FileDescriptorProto,
    field: &FieldDescriptorProto,
    include_label: bool,
) -> String {
    let label = if include_label {
        match field.label() {
            Label::Optional if file.syntax() == "proto3" => "",
            Label::Optional => "optional ",
            Label::Required => "required ",
            Label::Repeated => "repeated ",
        }
    } else {
        ""
    };
    let ty = map_type(file, field).unwrap_or_else(|| field_type(field).to_owned());
    let options = format_field_options(field);
    let label = if ty.starts_with("map<") { "" } else { label };
    format!(
        "{label}{ty} {} = {}{options};",
        field.name(),
        field.number()
    )
}

fn field_type(field: &FieldDescriptorProto) -> &str {
    match field.type_name() {
        "" => scalar(field.r#type()),
        name => name.trim_start_matches('.'),
    }
}

fn is_map_entry(item: &DescriptorProto) -> bool {
    item.options
        .as_ref()
        .is_some_and(|options| options.map_entry())
}

fn map_type(file: &FileDescriptorProto, field: &FieldDescriptorProto) -> Option<String> {
    if field.label() != Label::Repeated || field.r#type() != Type::Message {
        return None;
    }
    let entry = find_message(file, field.type_name()).filter(|entry| is_map_entry(entry))?;
    let key = entry.field.iter().find(|field| field.name() == "key")?;
    let value = entry.field.iter().find(|field| field.name() == "value")?;
    Some(format!(
        "map<{}, {}>",
        scalar(key.r#type()),
        field_type(value)
    ))
}

fn format_field_options(field: &FieldDescriptorProto) -> String {
    let mut options = Vec::new();
    if let Some(name) = &field.json_name {
        options.push(format!("json_name = {name:?}"));
    }
    if let Some(field_options) = &field.options {
        if field_options.deprecated.is_some() {
            options.push(format!("deprecated = {}", field_options.deprecated()));
        }
        if field_options.packed.is_some() {
            options.push(format!("packed = {}", field_options.packed()));
        }
        if field_options.lazy.is_some() {
            options.push(format!("lazy = {}", field_options.lazy()));
        }
        if field_options.weak.is_some() {
            options.push(format!("weak = {}", field_options.weak()));
        }
    }
    if options.is_empty() {
        String::new()
    } else {
        format!(" [{}]", options.join(", "))
    }
}

fn find_message<'a>(file: &'a FileDescriptorProto, type_name: &str) -> Option<&'a DescriptorProto> {
    let name = type_name.rsplit('.').next()?;
    fn find<'a>(items: &'a [DescriptorProto], name: &str) -> Option<&'a DescriptorProto> {
        items
            .iter()
            .find(|item| item.name() == name)
            .or_else(|| items.iter().find_map(|item| find(&item.nested_type, name)))
    }
    find(&file.message_type, name)
}

fn format_extensions(
    out: &mut String,
    file: &FileDescriptorProto,
    fields: &[FieldDescriptorProto],
    indent: usize,
) {
    let extendees: BTreeSet<_> = fields.iter().map(FieldDescriptorProto::extendee).collect();
    for extendee in extendees {
        line(
            out,
            indent,
            &format!("extend {} {{", extendee.trim_start_matches('.')),
        );
        for field in fields.iter().filter(|field| field.extendee() == extendee) {
            line(out, indent + 1, &format_field(file, field, true));
        }
        line(out, indent, "}\n");
    }
}

fn scalar(ty: Type) -> &'static str {
    match ty {
        Type::Double => "double",
        Type::Float => "float",
        Type::Int64 => "int64",
        Type::Uint64 => "uint64",
        Type::Int32 => "int32",
        Type::Fixed64 => "fixed64",
        Type::Fixed32 => "fixed32",
        Type::Bool => "bool",
        Type::String => "string",
        Type::Group => "group",
        Type::Message => "message",
        Type::Bytes => "bytes",
        Type::Uint32 => "uint32",
        Type::Enum => "enum",
        Type::Sfixed32 => "sfixed32",
        Type::Sfixed64 => "sfixed64",
        Type::Sint32 => "sint32",
        Type::Sint64 => "sint64",
    }
}

fn format_service(out: &mut String, service: &ServiceDescriptorProto) {
    line(out, 0, &format!("service {} {{", service.name()));
    for method in &service.method {
        let client = if method.client_streaming() {
            "stream "
        } else {
            ""
        };
        let server = if method.server_streaming() {
            "stream "
        } else {
            ""
        };
        line(
            out,
            1,
            &format!(
                "rpc {} ({client}{}) returns ({server}{});",
                method.name(),
                method.input_type(),
                method.output_type()
            ),
        );
    }
    out.push_str("}\n\n");
}

fn line(out: &mut String, indent: usize, text: &str) {
    for _ in 0..indent {
        out.push_str("  ");
    }
    out.push_str(text);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost_types::MethodDescriptorProto;
    use rstest::rstest;

    #[rstest]
    #[case::proto2("proto2", "optional ")]
    #[case::proto3("proto3", "")]
    fn dumps_descriptors_to_package_paths(#[case] syntax: &str, #[case] label: &str) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let file = FileDescriptorProto {
            name: Some("sample.proto".into()),
            package: Some("sample.v1".into()),
            syntax: Some(syntax.into()),
            dependency: vec!["google/protobuf/empty.proto".into()],
            public_dependency: vec![0],
            message_type: vec![DescriptorProto {
                name: Some("Ping".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("id".into()),
                    number: Some(1),
                    r#type: Some(Type::Int32 as i32),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            service: vec![ServiceDescriptorProto {
                name: Some("Example".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Watch".into()),
                    input_type: Some(".sample.v1.Ping".into()),
                    output_type: Some(".google.protobuf.Empty".into()),
                    server_streaming: Some(true),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        dump(
            &FileDescriptorSet { file: vec![file] }.encode_to_vec(),
            root,
        )
        .unwrap();

        let text = fs::read_to_string(root.join("sample/v1/sample.proto")).unwrap();
        assert_eq!(
            text,
            format!(
                "syntax = \"{syntax}\";\n\n\
                 package sample.v1;\n\n\
                 import public \"google/protobuf/empty.proto\";\n\n\
                 message Ping {{\n  {label}int32 id = 1;\n}}\n\n\
                 service Example {{\n  rpc Watch (.sample.v1.Ping) returns (stream .google.protobuf.Empty);\n}}\n\n"
            )
        );
    }

    #[test]
    fn formats_map_like_original() {
        let map_entry = DescriptorProto {
            name: Some("LabelsEntry".into()),
            field: vec![
                FieldDescriptorProto {
                    name: Some("key".into()),
                    number: Some(1),
                    r#type: Some(Type::String as i32),
                    ..Default::default()
                },
                FieldDescriptorProto {
                    name: Some("value".into()),
                    number: Some(2),
                    r#type: Some(Type::Int32 as i32),
                    ..Default::default()
                },
            ],
            options: Some(prost_types::MessageOptions {
                map_entry: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let file = FileDescriptorProto {
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Data".into()),
                nested_type: vec![map_entry],
                field: vec![FieldDescriptorProto {
                    name: Some("labels".into()),
                    number: Some(1),
                    label: Some(Label::Repeated as i32),
                    r#type: Some(Type::Message as i32),
                    type_name: Some(".Data.LabelsEntry".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let text = format_file(&file);
        assert_eq!(
            text,
            "syntax = \"proto3\";\n\nmessage Data {\n  map<string, int32> labels = 1;\n}\n\n"
        );
    }

    #[rstest]
    #[case::parent(Some("../bad.proto"), "", "unsafe proto file name")]
    #[case::absolute(None, "", "unsafe proto file name")]
    #[case::package_slash(Some("sample.proto"), "sample/bad", "unsafe protobuf package")]
    #[case::package_backslash(Some("sample.proto"), "sample\\bad", "unsafe protobuf package")]
    fn rejects_unsafe_output_paths(
        #[case] file_name: Option<&str>,
        #[case] package: &str,
        #[case] expected: &str,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let absolute = root.join("bad.proto");
        let file = FileDescriptorProto {
            name: Some(file_name.unwrap_or(absolute.as_str()).into()),
            package: Some(package.into()),
            ..Default::default()
        };

        let error = dump(
            &FileDescriptorSet { file: vec![file] }.encode_to_vec(),
            &root.join("output"),
        )
        .unwrap_err();
        assert!(error.to_string().starts_with(expected), "{error:#}");
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn rejects_missing_dependencies_before_writing_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let set = FileDescriptorSet {
            file: vec![
                FileDescriptorProto {
                    name: Some("first.proto".into()),
                    ..Default::default()
                },
                FileDescriptorProto {
                    name: Some("second.proto".into()),
                    dependency: vec!["missing.proto".into()],
                    ..Default::default()
                },
            ],
        };

        let error = dump(&set.encode_to_vec(), root).unwrap_err();
        assert_eq!(
            error.to_string(),
            "missing protobuf dependency missing.proto"
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }
}
