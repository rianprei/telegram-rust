//! Traits de ambiente do tradutor (portado do cranelift-wasm
//! 0.112.3; ver `super` p/ origem/licença).

#[macro_use]
mod spec;

pub(crate) use crate::wasm_translate::environ::spec::{
    FuncEnvironment, GlobalVariable, ModuleEnvironment, TargetEnvironment,
};
