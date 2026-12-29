//! Helper functions to gather information for each of the non-function sections of a
//! WebAssembly module.
//!
//! The code of these helper functions is straightforward since they only read metadata
//! about linear memories, tables, globals, etc. and store them for later use.
//!
//! The special case of the initialize expressions for table elements offsets or global variables
//! is handled, according to the semantics of WebAssembly, to only specific expressions that are
//! interpreted on the fly.
use crate::wasm_translate::environ::ModuleEnvironment;
use crate::wasm_translate::types::ConstExpr;
use crate::wasm_translate::{
    DataIndex, ElemIndex, FuncIndex, GlobalIndex, MemoryIndex, TableIndex, Tag, TagIndex,
    TypeIndex, WasmError, WasmResult,
};
use cranelift_entity::EntityRef;
use std::vec::Vec;
use wasmparser::{
    Data, DataKind, DataSectionReader, Element, ElementItems, ElementKind, ElementSectionReader,
    Export, ExportSectionReader, ExternalKind, FunctionSectionReader, GlobalSectionReader,
    ImportSectionReader, MemorySectionReader, TableSectionReader, TagSectionReader, TagType,
    TypeRef, TypeSectionReader,
};

use crate::wasm_gc::{
    AbstractHeap, ModuleField, ModuleHeap, ModuleStorage, ModuleTypeDef, ModuleTypeKind, ModuleVal,
};

fn module_val(environ: &dyn ModuleEnvironment, ty: wasmparser::ValType) -> ModuleVal {
    use crate::wasm_translate::WasmHeapType;
    match environ.convert_valtype(ty) {
        crate::wasm_translate::WasmValType::I32 => ModuleVal::I32,
        crate::wasm_translate::WasmValType::I64 => ModuleVal::I64,
        crate::wasm_translate::WasmValType::F32 => ModuleVal::F32,
        crate::wasm_translate::WasmValType::F64 => ModuleVal::F64,
        crate::wasm_translate::WasmValType::V128 => ModuleVal::V128,
        crate::wasm_translate::WasmValType::Ref(rt) => ModuleVal::Ref {
            nullable: rt.nullable,
            heap: match rt.heap_type {
                WasmHeapType::Concrete(index) => ModuleHeap::Concrete(index),
                WasmHeapType::Extern => ModuleHeap::Abstract(AbstractHeap::Extern),
                WasmHeapType::NoExtern => ModuleHeap::Abstract(AbstractHeap::NoExtern),
                WasmHeapType::Func => ModuleHeap::Abstract(AbstractHeap::Func),
                WasmHeapType::NoFunc => ModuleHeap::Abstract(AbstractHeap::NoFunc),
                WasmHeapType::Any => ModuleHeap::Abstract(AbstractHeap::Any),
                WasmHeapType::Eq => ModuleHeap::Abstract(AbstractHeap::Eq),
                WasmHeapType::I31 => ModuleHeap::Abstract(AbstractHeap::I31),
                WasmHeapType::Array => ModuleHeap::Abstract(AbstractHeap::Array),
                WasmHeapType::Struct => ModuleHeap::Abstract(AbstractHeap::Struct),
                WasmHeapType::None_ => ModuleHeap::Abstract(AbstractHeap::None),
                WasmHeapType::Exn => ModuleHeap::Abstract(AbstractHeap::Exn),
                WasmHeapType::NoExn => ModuleHeap::Abstract(AbstractHeap::NoExn),
            },
        },
    }
}

fn module_field(environ: &dyn ModuleEnvironment, field: wasmparser::FieldType) -> ModuleField {
    ModuleField {
        mutable: field.mutable,
        storage: match field.element_type {
            wasmparser::StorageType::I8 => ModuleStorage::I8,
            wasmparser::StorageType::I16 => ModuleStorage::I16,
            wasmparser::StorageType::Val(ty) => ModuleStorage::Val(module_val(environ, ty)),
        },
    }
}

fn tag(e: TagType) -> Tag {
    match e.kind {
        wasmparser::TagKind::Exception => Tag {
            ty: TypeIndex::from_u32(e.func_type_idx),
        },
    }
}

/// Parses the Type section of the wasm module.
pub fn parse_type_section<'a>(
    types: TypeSectionReader<'a>,
    environ: &mut dyn ModuleEnvironment<'a>,
) -> WasmResult<()> {
    let count = types.count();
    environ.reserve_types(count)?;

    for group in types {
        let group = group?;
        let mut defs = Vec::new();
        for subtype in group.into_types() {
            if subtype.composite_type.shared {
                return Err(WasmError::Unsupported(
                    "shared-everything fora do JIT".to_string(),
                ));
            }
            let supertype =
                match subtype.supertype_idx {
                    None => None,
                    Some(index) => Some(index.as_module_index().ok_or_else(|| {
                        WasmError::Unsupported("supertipo não-módulo".to_string())
                    })?),
                };
            let kind = match subtype.composite_type.inner {
                wasmparser::CompositeInnerType::Func(func) => ModuleTypeKind::Func {
                    params: func
                        .params()
                        .iter()
                        .map(|ty| module_val(environ, *ty))
                        .collect(),
                    results: func
                        .results()
                        .iter()
                        .map(|ty| module_val(environ, *ty))
                        .collect(),
                },
                wasmparser::CompositeInnerType::Struct(struct_ty) => ModuleTypeKind::Struct {
                    fields: struct_ty
                        .fields
                        .iter()
                        .map(|field| module_field(environ, *field))
                        .collect(),
                },
                wasmparser::CompositeInnerType::Array(array_ty) => ModuleTypeKind::Array {
                    field: module_field(environ, array_ty.0),
                },
            };
            defs.push(ModuleTypeDef {
                is_final: subtype.is_final,
                supertype,
                kind,
            });
        }
        environ.declare_rec_group(defs)?;
    }
    Ok(())
}

/// Parses the Import section of the wasm module.
pub fn parse_import_section<'data>(
    imports: ImportSectionReader<'data>,
    environ: &mut dyn ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_imports(imports.count())?;

    for entry in imports {
        let import = entry?;
        match import.ty {
            TypeRef::Func(sig) => {
                environ.declare_func_import(
                    TypeIndex::from_u32(sig),
                    import.module,
                    import.name,
                )?;
            }
            TypeRef::Memory(ty) => {
                environ.declare_memory_import(ty.into(), import.module, import.name)?;
            }
            TypeRef::Tag(e) => {
                environ.declare_tag_import(tag(e), import.module, import.name)?;
            }
            TypeRef::Global(ty) => {
                let ty = environ.convert_global_type(&ty);
                environ.declare_global_import(ty, import.module, import.name)?;
            }
            TypeRef::Table(ty) => {
                let ty = environ.convert_table_type(&ty)?;
                environ.declare_table_import(ty, import.module, import.name)?;
            }
        }
    }

    environ.finish_imports()?;
    Ok(())
}

/// Parses the Function section of the wasm module.
pub fn parse_function_section(
    functions: FunctionSectionReader,
    environ: &mut dyn ModuleEnvironment,
) -> WasmResult<()> {
    let num_functions = functions.count();
    if num_functions == u32::MAX {
        // We reserve `u32::MAX` for our own use in cranelift-entity.
        return Err(WasmError::ImplLimitExceeded);
    }

    environ.reserve_func_types(num_functions)?;

    for entry in functions {
        let sigindex = entry?;
        environ.declare_func_type(TypeIndex::from_u32(sigindex))?;
    }

    Ok(())
}

/// Parses the Table section of the wasm module.
pub fn parse_table_section(
    tables: TableSectionReader,
    environ: &mut dyn ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_tables(tables.count())?;

    for entry in tables {
        let entry = entry?;
        let ty = environ.convert_table_type(&entry.ty)?;
        let init = match entry.init {
            wasmparser::TableInit::Expr(expr) => Some(ConstExpr::from_wasmparser(expr)?.0),
            wasmparser::TableInit::RefNull => None,
        };
        environ.declare_table(ty, init)?;
    }

    Ok(())
}

/// Parses the Memory section of the wasm module.
pub fn parse_memory_section(
    memories: MemorySectionReader,
    environ: &mut dyn ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_memories(memories.count())?;

    for entry in memories {
        environ.declare_memory(entry?.into())?;
    }

    Ok(())
}

/// Parses the Tag section of the wasm module.
pub fn parse_tag_section(
    tags: TagSectionReader,
    environ: &mut dyn ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_tags(tags.count())?;

    for entry in tags {
        let tag = tag(entry?);
        environ.declare_tag(tag)?;
    }

    Ok(())
}

/// Parses the Global section of the wasm module.
pub fn parse_global_section(
    globals: GlobalSectionReader,
    environ: &mut dyn ModuleEnvironment,
) -> WasmResult<()> {
    environ.reserve_globals(globals.count())?;

    for entry in globals {
        let wasmparser::Global { ty, init_expr } = entry?;
        let (initializer, _escaped) = ConstExpr::from_wasmparser(init_expr)?;
        let ty = environ.convert_global_type(&ty);
        environ.declare_global(ty, initializer)?;
    }

    Ok(())
}

/// Parses the Export section of the wasm module.
pub fn parse_export_section<'data>(
    exports: ExportSectionReader<'data>,
    environ: &mut dyn ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_exports(exports.count())?;

    for entry in exports {
        let Export {
            name,
            ref kind,
            index,
        } = entry?;

        // The input has already been validated, so we should be able to
        // assume valid UTF-8 and use `from_utf8_unchecked` if performance
        // becomes a concern here.
        let index = index as usize;
        match *kind {
            ExternalKind::Func => environ.declare_func_export(FuncIndex::new(index), name)?,
            ExternalKind::Table => environ.declare_table_export(TableIndex::new(index), name)?,
            ExternalKind::Memory => environ.declare_memory_export(MemoryIndex::new(index), name)?,
            ExternalKind::Tag => environ.declare_tag_export(TagIndex::new(index), name)?,
            ExternalKind::Global => environ.declare_global_export(GlobalIndex::new(index), name)?,
        }
    }

    environ.finish_exports()?;
    Ok(())
}

/// Parses the Start section of the wasm module.
pub fn parse_start_section(index: u32, environ: &mut dyn ModuleEnvironment) -> WasmResult<()> {
    environ.declare_start_func(FuncIndex::from_u32(index))?;
    Ok(())
}

fn read_elems(items: &ElementItems) -> WasmResult<Vec<ConstExpr>> {
    use crate::wasm_translate::types::ConstOp;
    let mut elems = Vec::new();
    match items {
        ElementItems::Functions(funcs) => {
            for func in funcs.clone() {
                elems.push(ConstExpr::new([ConstOp::RefFunc(FuncIndex::from_u32(
                    func?,
                ))]));
            }
        }
        ElementItems::Expressions(_ty, funcs) => {
            for func in funcs.clone() {
                elems.push(ConstExpr::from_wasmparser(func?)?.0);
            }
        }
    }
    Ok(elems)
}

/// Parses the Element section of the wasm module.
pub fn parse_element_section<'data>(
    elements: ElementSectionReader<'data>,
    environ: &mut dyn ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_table_elements(elements.count())?;

    for (index, entry) in elements.into_iter().enumerate() {
        let Element {
            kind,
            items,
            range: _,
        } = entry?;
        let ty = match &items {
            ElementItems::Functions(_) => crate::wasm_translate::WasmRefType::FUNCREF,
            ElementItems::Expressions(ty, _) => environ.convert_ref_type(*ty),
        };
        let segments = read_elems(&items)?;
        match kind {
            ElementKind::Active {
                table_index,
                offset_expr,
            } => {
                let offset = ConstExpr::from_wasmparser(offset_expr)?.0;
                environ.declare_table_elements(
                    TableIndex::from_u32(table_index.unwrap_or(0)),
                    offset,
                    segments,
                )?
            }
            ElementKind::Passive => {
                let index = ElemIndex::from_u32(index as u32);
                environ.declare_passive_element(index, ty, segments)?;
            }
            ElementKind::Declared => {
                environ.declare_elements(segments)?;
            }
        }
    }
    Ok(())
}

/// Parses the Data section of the wasm module.
pub fn parse_data_section<'data>(
    data: DataSectionReader<'data>,
    environ: &mut dyn ModuleEnvironment<'data>,
) -> WasmResult<()> {
    environ.reserve_data_initializers(data.count())?;

    for (index, entry) in data.into_iter().enumerate() {
        let Data {
            kind,
            data,
            range: _,
        } = entry?;
        match kind {
            DataKind::Active {
                memory_index,
                offset_expr,
            } => {
                let offset = ConstExpr::from_wasmparser(offset_expr)?.0;
                environ.declare_data_initialization(
                    MemoryIndex::from_u32(memory_index),
                    offset,
                    data,
                )?;
            }
            DataKind::Passive => {
                let index = DataIndex::from_u32(index as u32);
                environ.declare_passive_data(index, data)?;
            }
        }
    }

    Ok(())
}
