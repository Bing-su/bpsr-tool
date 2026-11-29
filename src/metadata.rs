use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use hao::{
    Module,
    dotnet::{
        entries::{ResolutionScope, TypeDef, TypeDefOrRef, TypeRef},
        md::streams::tables_stream::MethodFlags,
        signature::TypeSig,
    },
};

#[derive(Clone, Debug)]
pub(crate) struct Table {
    pub name: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug)]
pub(crate) struct Field {
    pub name: String,
    pub kind: FieldKind,
}

#[derive(Clone, Debug)]
pub(crate) enum FieldKind {
    I32,
    I64,
    Bool,
    F32,
    String,
    Vector2,
    Vector3,
    Int32Array,
    Int64Array,
    NumberArray,
    StringArray,
    Vector2Array,
    Vector3Array,
    MlStringArray,
    Int32Table,
    StringTable,
    NumberTable,
    MlStringTable,
    StringTripleArray,
    KvIntInt,
    Other,
}

impl FieldKind {
    pub fn inline_size(&self) -> usize {
        match self {
            Self::I64 | Self::Vector2 => 8,
            Self::Vector3 => 12,
            Self::Bool => 1,
            _ => 4,
        }
    }
}

pub(crate) fn read_tables(path: &Utf8Path) -> Result<Vec<Table>> {
    let module = Module::from_path_no_resolve(path)
        .with_context(|| format!("invalid .NET metadata in {path}"))?;
    let mut types = module.all_types();
    // The first metadata row wins if multiple types map to the same table name.
    types.sort_by_key(|ty| ty.rid());

    let loader = types
        .iter()
        .find(|ty| {
            let ty = ty.get();
            ty.name == "<>c"
                && ty
                    .declaring_type
                    .upgrade()
                    .is_some_and(|parent| parent.get().name == "TableInitUtility")
        })
        .context("Panda.TableInitUtility/<>c not found")?
        .get();

    let returned = table_return_types(&loader);

    let mut tables = Vec::new();
    for ty in &types {
        let ty = ty.get();
        if !returned.contains(&ty.full_name()) && !returned.contains(&ty.name) {
            continue;
        }
        let name = table_name(&ty.name).to_owned();
        let fields = ty
            .properties
            .iter()
            .filter_map(|property| {
                let property = property.get();
                let getter = property.getter.as_ref()?.get();
                getter.is_public().then(|| Field {
                    name: property.name.clone(),
                    kind: classify(&property.signature.ty),
                })
            })
            .collect();
        tables.push(Table { name, fields });
    }
    if tables.is_empty() {
        bail!("no table return types found in Panda.Table.dll");
    }
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    tables.dedup_by(|a, b| a.name == b.name);
    Ok(tables)
}

fn table_return_types(loader: &TypeDef) -> BTreeSet<String> {
    // hao includes accessors in the type's method list.
    let accessor_rows = accessor_method_rows(loader);
    loader
        .methods
        .iter()
        .filter(|method| !accessor_rows.contains(&method.rid()))
        .filter_map(|method| {
            let method = method.get();
            if method.flags & MethodFlags::MemberAccessMask != MethodFlags::Assem {
                return None;
            }
            match &method.signature.ret {
                TypeSig::Class(TypeDefOrRef::TypeDef(ty)) => Some(ty.get().full_name()),
                TypeSig::Class(TypeDefOrRef::TypeRef(ty)) if is_local_type_ref(&ty.get()) => {
                    Some(ty.get().full_name())
                }
                _ => None,
            }
        })
        .collect()
}

fn accessor_method_rows(ty: &TypeDef) -> BTreeSet<u32> {
    let mut rows = BTreeSet::new();
    for property in &ty.properties {
        let property = property.get();
        rows.extend(
            property
                .getter
                .iter()
                .chain(&property.setter)
                .chain(&property.other_methods)
                .map(|method| method.rid()),
        );
    }
    for event in &ty.events {
        let event = event.get();
        rows.extend(
            event
                .add
                .iter()
                .chain(&event.remove)
                .chain(&event.fire)
                .chain(&event.other_methods)
                .map(|method| method.rid()),
        );
    }
    rows
}

fn is_local_type_ref(ty: &TypeRef) -> bool {
    match &ty.scope {
        Some(ResolutionScope::Module(_)) => true,
        Some(ResolutionScope::TypeRef(parent)) => is_local_type_ref(&parent.get()),
        _ => false,
    }
}

fn table_name(name: &str) -> &str {
    // Generated table row types use either the Base or Data suffix.
    name.strip_suffix("Base")
        .or_else(|| name.strip_suffix("Data"))
        .unwrap_or(name)
}

fn classify(ty: &TypeSig) -> FieldKind {
    match ty {
        TypeSig::Primitive(ty) => classify_name(ty.keyword()),
        TypeSig::Class(ty) | TypeSig::ValueType(ty) => classify_name(&ty.full_name()),
        TypeSig::ByRef(ty) => classify(ty),
        _ => FieldKind::Other,
    }
}

fn classify_name(name: &str) -> FieldKind {
    match name {
        "System.Int32" | "int" => FieldKind::I32,
        "System.Int64" | "long" => FieldKind::I64,
        "System.Boolean" | "bool" => FieldKind::Bool,
        "System.Single" | "float" => FieldKind::F32,
        "System.String" | "string" => FieldKind::String,
        "UnityEngine.Vector2" => FieldKind::Vector2,
        "UnityEngine.Vector3" => FieldKind::Vector3,
        "Bokura.Table.Int32Array" => FieldKind::Int32Array,
        "Bokura.Table.Int64Array" => FieldKind::Int64Array,
        "Bokura.Table.NumberArray" => FieldKind::NumberArray,
        "Bokura.Table.StringArray" => FieldKind::StringArray,
        "Bokura.Table.Vector2Array" => FieldKind::Vector2Array,
        "Bokura.Table.Vector3Array" => FieldKind::Vector3Array,
        "Bokura.Table.MLStringArray" => FieldKind::MlStringArray,
        "Bokura.Table.Int32Table" => FieldKind::Int32Table,
        "Bokura.Table.StringTable" => FieldKind::StringTable,
        "Bokura.Table.NumberTable" => FieldKind::NumberTable,
        "Bokura.Table.MLStringTable" => FieldKind::MlStringTable,
        "Bokura.Table.StringTripleArray" => FieldKind::StringTripleArray,
        "Bokura.Table.KVIntInt" => FieldKind::KvIntInt,
        _ => FieldKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hao::dotnet::{
        entries::{Entry, Field as ManagedField, Method, Property},
        md::streams::tables_stream::{FieldFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{FieldSig, MethodSig, PropertySig},
    };
    use rstest::rstest;

    #[test]
    fn maps_external_vector3_signature() {
        let mut module = Module::new("Test", ModuleKind::Dll, TargetRuntime::NetFramework);
        let vector3 = module.corlib_type("UnityEngine.Vector3").unwrap();
        let signature = TypeSig::ByRef(Box::new(TypeSig::ValueType(vector3)));
        assert!(matches!(classify(&signature), FieldKind::Vector3));
    }

    #[test]
    fn reads_first_loader_type_and_keeps_property_order() {
        let temp = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(temp.path())
            .unwrap()
            .join("Panda.Table.dll");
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
        let cached_row = module.add_static_class("Panda", "CachedTableData").unwrap();
        let cached_type = TypeSig::class(TypeDefOrRef::TypeDef(cached_row));
        let getter = TypeDef::add_method(
            &loader,
            Method::new(
                MethodFlags::Assem | MethodFlags::Static | MethodFlags::SpecialName,
                "get_Cache",
                MethodSig::new_static(cached_type.clone(), vec![]),
            ),
        );
        loader.get_mut().properties.push(Entry::new(Property {
            name: "Cache".into(),
            signature: PropertySig {
                ty: cached_type,
                ..Default::default()
            },
            getter: Some(getter),
            ..Default::default()
        }));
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
        let duplicate = module
            .add_static_class("Panda", "ExampleTableData")
            .unwrap();
        TypeDef::add_method(
            &loader,
            Method::new(
                MethodFlags::Assem | MethodFlags::Static,
                "LoadLegacy",
                MethodSig::new_static(TypeSig::class(TypeDefOrRef::TypeDef(duplicate)), vec![]),
            ),
        );
        for (name, ty, access) in [
            ("ZId", TypeSig::INT64, MethodFlags::Public),
            ("Internal", TypeSig::INT32, MethodFlags::Assem),
            ("AName", TypeSig::STRING, MethodFlags::Public),
            ("Count", TypeSig::INT32, MethodFlags::Public),
        ] {
            let getter = TypeDef::add_method(
                &row,
                Method::new(
                    access | MethodFlags::Static,
                    format!("get_{name}"),
                    MethodSig::new_static(ty.clone(), vec![]),
                ),
            );
            row.get_mut().properties.push(Entry::new(Property {
                name: name.into(),
                signature: PropertySig {
                    ty,
                    ..Default::default()
                },
                getter: Some(getter),
                ..Default::default()
            }));
        }

        let guid = module.corlib_type("System.Guid").unwrap();
        let mut field = ManagedField::new(
            FieldFlags::Static | FieldFlags::HasFieldRVA,
            "Data",
            FieldSig {
                ty: TypeSig::value_type(guid),
            },
        );
        field.initial_value = Some(vec![0; 16]);
        TypeDef::add_field(&utility, field);
        module.write_to_path(&path).unwrap();

        let tables = read_tables(&path).unwrap();
        let [table] = tables.as_slice() else {
            panic!("expected one table, got {tables:?}");
        };
        assert_eq!(table.name, "ExampleTable");
        assert!(
            matches!(
                table.fields.as_slice(),
                [
                    Field { name: id, kind: FieldKind::I64 },
                    Field { name, kind: FieldKind::String },
                    Field { name: count, kind: FieldKind::I32 },
                ] if id == "ZId" && name == "AName" && count == "Count"
            ),
            "{:?}",
            table.fields
        );
    }

    #[rstest]
    #[case::base("AvatarShowTableBase", "AvatarShowTable")]
    #[case::data("LegacyTableData", "LegacyTable")]
    #[case::no_suffix("PlainTable", "PlainTable")]
    fn normalizes_table_type_names(#[case] name: &str, #[case] expected: &str) {
        assert_eq!(table_name(name), expected);
    }
}
