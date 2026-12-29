//! Tradutor WASM -> CLIF **próprio**, sobre `cranelift-frontend`/
//! `cranelift-codegen` 0.13x (linha suportada).
//!
//! Origem e licença: portado do `cranelift-wasm` 0.112.3 (a última
//! versão pública do tradutor, EOL desde 2024-11), do projeto
//! Wasmtime/Cranelift (Bytecode Alliance), licenciado sob
//! **Apache-2.0 WITH LLVM-exception** — texto integral em
//! `LICENSE-APACHE-2.0-WITH-LLVM-EXCEPTION` neste diretório.
//! Arquivos portados: `code_translator.rs`,
//! `code_translator/bounds_checks.rs`, `environ/spec.rs`,
//! `func_translator.rs`, `heap.rs`, `module_translator.rs`,
//! `sections_translator.rs`, `state.rs`, `table.rs`,
//! `translation_utils.rs`. Mudanças nossas: adaptação às APIs do
//! cranelift 0.13x, tipos mínimos próprios em `types.rs`
//! (substituindo o `wasmtime-types` 25, que fixava
//! `cranelift-entity` 0.112.3), remoção do ambiente dummy e das
//! dependências `itertools`/`hashbrown`, e as extensões de
//! exception-handling (legado+final) e `call_ref` marcadas nos
//! arquivos.
//!
//! Por que próprio: o `cranelift-wasm` público morreu em 0.112.3,
//! incompatível com codegen novo e com dois CVEs críticos de
//! sandbox escape sem patch (CVE-2026-115889/115893 — mitigados
//! por caps em `wasm_jit.rs` até esta troca). O tradutor vivo do
//! Wasmtime é interno e pressupõe o runtime dele (VMContext,
//! libcalls, GC heap); nosso runtime/ABI já existia em
//! `wasm_jit.rs`, então o tradutor próprio é a peça que faltava.

mod code_translator;
mod environ;
mod func_translator;
mod heap;
mod module_translator;
mod sections_translator;
mod state;
mod table;
mod translation_utils;
pub(crate) mod types;

pub(crate) use crate::wasm_translate::environ::{
    FuncEnvironment, GlobalVariable, ModuleEnvironment, TargetEnvironment,
};
pub(crate) use crate::wasm_translate::func_translator::FuncTranslator;
pub(crate) use crate::wasm_translate::heap::{Heap, HeapData, HeapStyle};
pub(crate) use crate::wasm_translate::module_translator::translate_module;
pub(crate) use crate::wasm_translate::state::FuncTranslationState;
pub(crate) use crate::wasm_translate::types::*;

/// Códigos de trap próprios. O cranelift 0.13x só reserva 5 códigos
/// (stack overflow, integer overflow, heap OOB, div-by-zero, bad conversion);
/// os demais traps WASM são códigos "user" definidos por nós e reconhecidos
/// pelo runtime (wasm_jit::JitTrap::from_code). 1/2 são host/deadline.
pub mod trap {
    use cranelift_codegen::ir::TrapCode;
    pub const HOST: TrapCode = TrapCode::unwrap_user(1);
    pub const DEADLINE: TrapCode = TrapCode::unwrap_user(2);
    pub const UNREACHABLE: TrapCode = TrapCode::unwrap_user(3);
    pub const HEAP_OUT_OF_BOUNDS: TrapCode = TrapCode::unwrap_user(4);
    pub const HEAP_MISALIGNED: TrapCode = TrapCode::unwrap_user(5);
    pub const TABLE_OUT_OF_BOUNDS: TrapCode = TrapCode::unwrap_user(6);
    pub const INDIRECT_CALL_TO_NULL: TrapCode = TrapCode::unwrap_user(7);
    pub const BAD_SIGNATURE: TrapCode = TrapCode::unwrap_user(8);
    pub const INTERRUPT: TrapCode = TrapCode::unwrap_user(9);
    pub const NULL_REFERENCE: TrapCode = TrapCode::unwrap_user(10);
    pub const NULL_I31_REF: TrapCode = TrapCode::unwrap_user(11);
    /// `memory.atomic.wait` em thread que não pode bloquear
    /// (main thread): trap declarado, nunca bloqueio.
    pub const ATOMIC_WAIT_MAIN_THREAD: TrapCode = TrapCode::unwrap_user(12);
    /// `ref.cast` falhou (GC).
    pub const CAST_FAILURE: TrapCode = TrapCode::unwrap_user(13);
    /// Acesso a array GC fora de faixa.
    pub const ARRAY_OUT_OF_BOUNDS: TrapCode = TrapCode::unwrap_user(14);
    /// Cap do heap GC estourado (OOM limpo).
    pub const GC_OUT_OF_MEMORY: TrapCode = TrapCode::unwrap_user(15);
}

/// Região de alias (cranelift 0.13x: regiões são entidades do DFG, não mais
/// enum fixo Heap/Table). user_ids estáveis por função; inlining desligado,
/// então unicidade por função basta. Semântica preservada do 0.112:
/// heap, tabela/globais e vmctx/outros são categorias disjuntas.
pub fn alias_region(
    func: &mut cranelift_codegen::ir::Function,
    user_id: u32,
    description: &'static str,
) -> cranelift_codegen::ir::AliasRegion {
    func.dfg
        .alias_regions
        .insert(cranelift_codegen::ir::AliasRegionData {
            user_id,
            description: description.into(),
        })
}
pub const ALIAS_TABLE: u32 = 1;
pub const ALIAS_HEAP: u32 = 2;

/// Carrega um i64/ponteiro do vmctx (parâmetro especial VMContext) no
/// offset dado. Substitui o `symbol_value` de GlobalValue VMContext/Load,
/// que o codegen 0.13x não baixa mais (ISLE sem regra) — base/bound de
/// heap e tabela são relidos a cada acesso, como antes (grow/import JS
/// podem mudar os valores entre acessos).
pub fn load_vmctx(
    pos: &mut cranelift_codegen::cursor::FuncCursor<'_>,
    ty: cranelift_codegen::ir::Type,
    offset: i32,
) -> cranelift_codegen::ir::Value {
    use cranelift_codegen::ir::InstBuilder;
    let vmctx = pos
        .func
        .special_param(cranelift_codegen::ir::ArgumentPurpose::VMContext)
        .expect("função WASM sem parâmetro vmctx");
    pos.ins().load(
        ty,
        cranelift_codegen::ir::MemFlagsData::trusted(),
        vmctx,
        offset,
    )
}
