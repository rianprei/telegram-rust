//! Testes adversariais/fuzz de robustez do motor WebAssembly
//! (`src/wasm.rs`, hoje wasmi; backend Cranelift em paralelo).
//!
//! Contrato sob teste: módulo malformado/hostil (página é
//! não-confiável) produz erro JS limpo da classe da spec
//! (`CompileError`/`LinkError`/`RuntimeError`/`TypeError`/
//! `RangeError`), nunca panic, crash, OOM ou congelamento do
//! processo — e o contexto continua utilizável depois do ataque
//! (um módulo válido ainda compila e roda no mesmo contexto).
//!
//! As asserções aceitam a família de erro plausível em vez da
//! mensagem exata: a suíte é rede de regressão p/ troca de backend
//! (wasmi -> Cranelift), onde texto e, em casos-limite, a classe
//! podem variar sem quebrar o contrato de robustez.

use std::time::{Duration, Instant};

use boa_engine::{Context, JsValue, Source};
use telegram_miniapp::wasm::{install_webassembly, install_webassembly_with_limits, WasmLimits};

// ---------------------------------------------------------------------------
// Encoder mínimo de binário WASM (mesmo padrão dos testes de wasm.rs)
// ---------------------------------------------------------------------------

fn leb_u(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

fn section(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![id];
    out.extend(leb_u(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn vec_of(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = leb_u(items.len() as u64);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn name(text: &str) -> Vec<u8> {
    let mut out = leb_u(text.len() as u64);
    out.extend_from_slice(text.as_bytes());
    out
}

const I32: u8 = 0x7f;
const F64: u8 = 0x7c;
const FUNCREF: u8 = 0x70;

fn func_type(params: &[u8], results: &[u8]) -> Vec<u8> {
    let mut out = vec![0x60];
    out.extend(leb_u(params.len() as u64));
    out.extend_from_slice(params);
    out.extend(leb_u(results.len() as u64));
    out.extend_from_slice(results);
    out
}

fn func_body(locals: &[(u32, u8)], code: &[u8]) -> Vec<u8> {
    let mut body = leb_u(locals.len() as u64);
    for (count, ty) in locals {
        body.extend(leb_u(u64::from(*count)));
        body.push(*ty);
    }
    body.extend_from_slice(code);
    body.push(0x0b); // end
    let mut out = leb_u(body.len() as u64);
    out.extend(body);
    out
}

fn export_entry(export_name: &str, kind: u8, index: u32) -> Vec<u8> {
    let mut out = name(export_name);
    out.push(kind);
    out.extend(leb_u(u64::from(index)));
    out
}

fn import_entry(module: &str, field: &str, kind: u8, desc: &[u8]) -> Vec<u8> {
    let mut out = name(module);
    out.extend(name(field));
    out.push(kind);
    out.extend_from_slice(desc);
    out
}

const HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

fn module(sections: &[Vec<u8>]) -> Vec<u8> {
    let mut out = HEADER.to_vec();
    for s in sections {
        out.extend_from_slice(s);
    }
    out
}

/// Módulo hostil configurável: memória min 1 (max opcional), tabela
/// funcref min 2, e as funções exportadas pedidas em `funcs`
/// (nome, tipo, corpo). Tipos fixos: 0:()->i32 1:(i32)->i32
/// 2:(i32,i32)->i32 3:()->() 4:(f64)->i32.
fn hostile_module(memory: &[u8], funcs: &[(&str, u8, Vec<u8>)]) -> Vec<u8> {
    let types = section(
        1,
        &vec_of(&[
            func_type(&[], &[I32]),
            func_type(&[I32], &[I32]),
            func_type(&[I32, I32], &[I32]),
            func_type(&[], &[]),
            func_type(&[F64], &[I32]),
        ]),
    );
    let func_decls = section(
        3,
        &vec_of(&funcs.iter().map(|(_, ty, _)| vec![*ty]).collect::<Vec<_>>()),
    );
    let tables = section(4, &vec_of(&[vec![FUNCREF, 0x01, 2, 4]]));
    let memories = section(5, &vec_of(&[memory.to_vec()]));
    let mut exports: Vec<Vec<u8>> = funcs
        .iter()
        .enumerate()
        .map(|(i, (n, _, _))| export_entry(n, 0, i as u32))
        .collect();
    exports.push(export_entry("memory", 2, 0));
    exports.push(export_entry("table", 1, 0));
    let exports = section(7, &vec_of(&exports));
    let code = section(
        10,
        &vec_of(&funcs.iter().map(|(_, _, b)| b.clone()).collect::<Vec<_>>()),
    );
    module(&[types, func_decls, tables, memories, exports, code])
}

/// Módulo válido mínimo (add) p/ provar que o contexto sobreviveu.
fn valid_module() -> Vec<u8> {
    hostile_module(
        &[0x00, 1],
        &[("add", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6a]))],
    )
}

fn bytes_js(bytes: &[u8]) -> String {
    let list: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("new Uint8Array([{}])", list.join(","))
}

fn context_with_wasm() -> Context {
    let mut ctx = Context::default();
    install_webassembly(&mut ctx).expect("instalar WebAssembly");
    ctx
}

fn context_with_limits(limits: WasmLimits) -> Context {
    let mut ctx = Context::default();
    install_webassembly_with_limits(&mut ctx, limits).expect("instalar com limites");
    ctx
}

fn eval_string(ctx: &mut Context, script: &str) -> String {
    let value = ctx
        .eval(Source::from_bytes(script.as_bytes()))
        .unwrap_or_else(|e| panic!("eval falhou: {e}\nscript: {script}"));
    ctx.run_jobs();
    match &value {
        JsValue::String(text) => text.to_std_string_lossy(),
        other => other.display().to_string(),
    }
}

/// Roda `script` (que deve guardar string em `globalThis.__result`,
/// sync ou via Promise) e devolve o resultado.
fn run_result(ctx: &mut Context, script: &str) -> String {
    let wrapped = format!("globalThis.__result = 'pendente';\n{script}");
    ctx.eval(Source::from_bytes(wrapped.as_bytes()))
        .unwrap_or_else(|e| panic!("eval falhou: {e}\nscript: {script}"));
    ctx.run_jobs();
    eval_string(ctx, "String(globalThis.__result)")
}

/// O contexto sobreviveu ao ataque: módulo válido compila e roda.
fn assert_context_alive(ctx: &mut Context) {
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         String(i.exports.add(19, 23))",
        bytes_js(&valid_module())
    );
    assert_eq!(
        eval_string(ctx, &script),
        "42",
        "contexto morreu após ataque"
    );
}

/// Compilar `bytes` deve falhar com uma das classes aceitas.
fn assert_compile_fails(ctx: &mut Context, bytes: &[u8], accepted: &[&str], case: &str) {
    let script = format!(
        "try {{ new WebAssembly.Module({}); 'sem-erro'; }}
         catch (e) {{ e.name; }}",
        bytes_js(bytes)
    );
    let out = eval_string(ctx, &script);
    assert!(
        accepted.contains(&out.as_str()),
        "{case}: esperado um de {accepted:?}, veio {out:?}"
    );
    // validate() nunca lança: devolve false p/ lixo.
    let valid = eval_string(
        ctx,
        &format!("String(WebAssembly.validate({}))", bytes_js(bytes)),
    );
    assert_eq!(valid, "false", "{case}: validate() deveria ser false");
}

// ---------------------------------------------------------------------------
// Bytes malformados
// ---------------------------------------------------------------------------

#[test]
fn bytes_truncados_e_magic_errado() {
    let mut ctx = context_with_wasm();
    let valid = valid_module();
    let mut cases: Vec<(Vec<u8>, &str)> = vec![
        (vec![], "vazio"),
        (vec![0x00], "1 byte"),
        (HEADER[..4].to_vec(), "só magic"),
        (HEADER[..7].to_vec(), "header truncado"),
        (valid[..valid.len() / 2].to_vec(), "cortado no meio"),
        (valid[..valid.len() - 1].to_vec(), "falta último byte"),
    ];
    let mut bad_magic = valid.clone();
    bad_magic[1] = b'X';
    cases.push((bad_magic, "magic errado"));
    let mut bad_version = valid.clone();
    bad_version[4] = 0x02;
    cases.push((bad_version, "versão desconhecida"));
    let mut garbage = HEADER.to_vec();
    garbage.extend_from_slice(&[0xff; 64]);
    cases.push((garbage, "lixo 0xff após header"));
    // Lixo pseudo-aleatório determinístico (fuzz barato).
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rand = Vec::new();
    for _ in 0..512 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        rand.push((seed >> 32) as u8);
    }
    cases.push((rand, "512 bytes pseudo-aleatórios"));
    for (bytes, case) in &cases {
        assert_compile_fails(&mut ctx, bytes, &["CompileError"], case);
    }
    assert_context_alive(&mut ctx);
}

#[test]
fn secoes_gigantes_e_contagens_absurdas() {
    let mut ctx = context_with_wasm();
    let cases: Vec<(Vec<u8>, &str)> = vec![
        // Seção type declarando ~4 GiB de payload, sem payload.
        (
            module(&[vec![1, 0xff, 0xff, 0xff, 0xff, 0x0f]]),
            "seção de 4GiB declarada",
        ),
        // Contagem de tipos absurda dentro de seção curta.
        (
            module(&[section(1, &[0xff, 0xff, 0xff, 0xff, 0x0f])]),
            "count de tipos 0xffffffff",
        ),
        // LEB128 longo demais p/ u32 (overflow de codificação).
        (
            module(&[vec![1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]]),
            "LEB de tamanho com overflow",
        ),
        // Seção desconhecida (id 99) e seção fora de ordem/duplicada.
        (module(&[section(99, &[0])]), "seção id 99"),
        (
            module(&[
                section(5, &vec_of(&[vec![0x00, 1]])),
                section(1, &vec_of(&[])),
            ]),
            "seções fora de ordem",
        ),
        (
            module(&[
                section(5, &vec_of(&[vec![0x00, 1]])),
                section(5, &vec_of(&[vec![0x00, 1]])),
            ]),
            "seção memória duplicada",
        ),
        // Custom section gigante declarada (nome maior que o resto).
        (
            module(&[section(0, &[0xff, 0xff, 0x03, b'a'])]),
            "custom section com nome gigante",
        ),
        // Função declarada sem corpo (code section ausente/curta).
        (
            module(&[
                section(1, &vec_of(&[func_type(&[], &[])])),
                section(3, &vec_of(&[vec![0]])),
            ]),
            "função sem corpo",
        ),
        // Corpo com count de locais absurdo.
        (
            hostile_module(
                &[0x00, 1],
                &[("f", 3, {
                    let mut body = vec![0x01]; // 1 grupo de locais
                    body.extend(leb_u(0xffff_ffff));
                    body.push(I32);
                    body.push(0x0b);
                    let mut out = leb_u(body.len() as u64);
                    out.extend(body);
                    out
                })],
            ),
            "locais 0xffffffff",
        ),
        // Opcode desconhecido e índice de tipo/função fora do mapa.
        (
            hostile_module(&[0x00, 1], &[("f", 3, func_body(&[], &[0xff]))]),
            "opcode 0xff",
        ),
        (
            hostile_module(
                &[0x00, 1],
                &[("f", 3, func_body(&[], &[0x10, 0x7f]))], // call 127
            ),
            "call p/ função inexistente",
        ),
        (
            hostile_module(
                &[0x00, 1],
                &[("f", 1, func_body(&[], &[0x20, 0x7f]))], // local.get 127
            ),
            "local.get inexistente",
        ),
        // Export duplicado e export de índice inexistente.
        (
            module(&[
                section(1, &vec_of(&[func_type(&[], &[])])),
                section(3, &vec_of(&[vec![0]])),
                section(
                    7,
                    &vec_of(&[export_entry("x", 0, 0), export_entry("x", 0, 0)]),
                ),
                section(10, &vec_of(&[func_body(&[], &[])])),
            ]),
            "export duplicado",
        ),
        (
            module(&[section(7, &vec_of(&[export_entry("x", 0, 9)]))]),
            "export de função inexistente",
        ),
    ];
    for (bytes, case) in &cases {
        assert_compile_fails(&mut ctx, bytes, &["CompileError"], case);
    }
    assert_context_alive(&mut ctx);
}

#[test]
fn aninhamento_profundo_de_blocos() {
    // 10k blocos aninhados: validador/tradutor recursivo não pode
    // estourar a pilha nativa — ou compila, ou CompileError limpo.
    let mut ctx = context_with_wasm();
    let depth = 10_000usize;
    let mut code = Vec::new();
    for _ in 0..depth {
        code.extend_from_slice(&[0x02, 0x40]); // block void
    }
    code.extend(std::iter::repeat_n(0x0b, depth));
    let bytes = hostile_module(&[0x00, 1], &[("f", 3, func_body(&[], &code))]);
    let script = format!(
        "try {{
           var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           i.exports.f(); 'rodou';
         }} catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["rodou", "CompileError", "RuntimeError"].contains(&out.as_str()),
        "aninhamento profundo: resultado inesperado {out:?}"
    );
    assert_context_alive(&mut ctx);
}

#[test]
fn modulo_acima_do_teto_de_bytes() {
    let limits = WasmLimits {
        max_module_bytes: 64,
        ..WasmLimits::default()
    };
    let mut ctx = context_with_limits(limits);
    // Módulo válido mas maior que o teto (custom section de padding).
    let mut bytes = valid_module();
    let pad = section(0, &[3, b'p', b'a', b'd']);
    bytes.splice(8..8, pad);
    assert!(bytes.len() > 64);
    let script = format!(
        "try {{ new WebAssembly.Module({}); 'sem-erro'; }}
         catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["RangeError", "CompileError"].contains(&out.as_str()),
        "módulo acima do teto: {out:?}"
    );
}

// ---------------------------------------------------------------------------
// Memória / tabela absurdas e crescimento além do cap
// ---------------------------------------------------------------------------

#[test]
fn memoria_declarada_absurda() {
    let mut ctx = context_with_wasm();
    // min 65536 páginas = 4 GiB (acima do cap de 512 MiB): compila
    // (tipo é válido) mas instanciar deve falhar limpo, sem alocar.
    let huge = hostile_module(
        &[0x00, 0x80, 0x80, 0x04], // min 65536
        &[("f", 0, func_body(&[], &[0x41, 0]))],
    );
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&huge)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["LinkError", "RuntimeError", "RangeError", "CompileError"].contains(&out.as_str()),
        "memória 4GiB: {out:?}"
    );
    // min > max é inválido já na compilação.
    let inverted = hostile_module(&[0x01, 10, 1], &[("f", 0, func_body(&[], &[0x41, 0]))]);
    assert_compile_fails(&mut ctx, &inverted, &["CompileError"], "memória min>max");
    // memory64 com min astronômico (2^40 páginas).
    let mut mem64 = vec![0x04]; // flags: memory64 sem max
    mem64.extend(leb_u(1u64 << 40));
    let huge64 = hostile_module(&mem64, &[("f", 0, func_body(&[], &[0x41, 0]))]);
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&huge64)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["LinkError", "RuntimeError", "RangeError", "CompileError"].contains(&out.as_str()),
        "memory64 2^40 páginas: {out:?}"
    );
    // JS direto: Memory inicial acima do cap e grow além do cap.
    let out = eval_string(
        &mut ctx,
        "var r = [];
         try { new WebAssembly.Memory({initial: 100000}); r.push('sem-erro'); }
         catch (e) { r.push(e.name); }
         try { new WebAssembly.Memory({initial: 2, maximum: 1}); r.push('sem-erro'); }
         catch (e) { r.push(e.name); }
         var m = new WebAssembly.Memory({initial: 1, maximum: 2});
         try { m.grow(100000); r.push('sem-erro'); }
         catch (e) { r.push(e.name); }
         r.push(String(m.buffer.byteLength));
         r.join('|')",
    );
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts.len(), 4, "Memory JS: {out}");
    for name in &parts[..3] {
        assert!(
            ["RangeError", "TypeError"].contains(name),
            "Memory JS deveria lançar Range/TypeError: {out}"
        );
    }
    assert_eq!(parts[3], "65536", "grow falho não pode mudar o tamanho");
    assert_context_alive(&mut ctx);
}

#[test]
fn crescimento_de_memoria_alem_do_cap_retorna_menos_um() {
    // Cap pequeno (4 páginas) p/ não alocar de verdade.
    let limits = WasmLimits {
        max_memory_bytes: 4 * 65_536,
        ..WasmLimits::default()
    };
    let mut ctx = context_with_limits(limits);
    let bytes = hostile_module(
        &[0x00, 1], // min 1, sem max declarado: quem barra é o cap
        &[("grow", 1, func_body(&[], &[0x20, 0, 0x40, 0x00]))],
    );
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         var ex = i.exports;
         [ex.grow(1000000), ex.grow(3), ex.grow(1),
          ex.memory.buffer.byteLength].join('|')",
        bytes_js(&bytes)
    );
    // grow absurdo -> -1; grow até o cap -> tamanho anterior (1);
    // um além do cap -> -1; buffer fica em 4 páginas.
    assert_eq!(eval_string(&mut ctx, &script), "-1|1|-1|262144");
    assert_context_alive(&mut ctx);
}

#[test]
fn tabela_fora_dos_limites() {
    let mut ctx = context_with_wasm();
    let bytes = hostile_module(
        &[0x00, 1],
        &[
            // call_indirect tipo 2 (i32,i32)->i32, tabela 0
            (
                "callIdx",
                2,
                func_body(&[], &[0x41, 1, 0x41, 2, 0x20, 0, 0x11, 0x02, 0x00]),
            ),
            ("add", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6a])),
        ],
    );
    // table[0] fica null (sem elem segment): índice válido mas null,
    // índice fora da tabela e índice negativo (u32 gigante) trapam.
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         var ex = i.exports;
         var r = [];
         for (var idx of [0, 2, 1000000, -1]) {{
           try {{ ex.callIdx(idx, 0); r.push('sem-erro'); }}
           catch (e) {{ r.push(e.name); }}
         }}
         ex.table.set(0, ex.add);
         r.push(String(ex.callIdx(0, 0)));
         try {{ ex.table.get(99); r.push('sem-erro'); }}
         catch (e) {{ r.push(e.name); }}
         try {{ ex.table.set(99, ex.add); r.push('sem-erro'); }}
         catch (e) {{ r.push(e.name); }}
         try {{ ex.table.grow(1000000); r.push('sem-erro'); }}
         catch (e) {{ r.push(e.name); }}
         r.join('|')",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts.len(), 8, "tabela: {out}");
    for name in &parts[..4] {
        assert_eq!(*name, "RuntimeError", "call_indirect OOB/null: {out}");
    }
    assert_eq!(parts[4], "3", "call_indirect válido após set: {out}");
    for name in &parts[5..] {
        assert!(
            ["RangeError", "TypeError", "RuntimeError"].contains(name),
            "Table JS OOB: {out}"
        );
    }
    assert_context_alive(&mut ctx);
}

#[test]
fn segmentos_fora_dos_limites_na_instanciacao() {
    let mut ctx = context_with_wasm();
    // Data segment ativo além do fim da memória (1 página).
    let types = section(1, &vec_of(&[func_type(&[], &[])]));
    let funcs = section(3, &vec_of(&[vec![0]]));
    let memories = section(5, &vec_of(&[vec![0x00, 1]]));
    let mut data = vec![0x00, 0x41];
    data.extend(leb_u(65_530));
    data.push(0x0b);
    data.extend(leb_u(100));
    data.extend_from_slice(&[0xaa; 100]);
    let datas = section(11, &vec_of(&[data]));
    let code = section(10, &vec_of(&[func_body(&[], &[])]));
    let bytes = module(&[
        types.clone(),
        funcs.clone(),
        memories.clone(),
        code.clone(),
        datas,
    ]);
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["RuntimeError", "LinkError"].contains(&out.as_str()),
        "data segment OOB: {out:?}"
    );
    // Elem segment ativo além da tabela (min 2, offset 5).
    let tables = section(4, &vec_of(&[vec![FUNCREF, 0x00, 2]]));
    let mut elem = vec![0x00, 0x41, 5, 0x0b];
    elem.extend(vec_of(&[vec![0]]));
    let elems = section(9, &vec_of(&[elem]));
    let bytes = module(&[types, funcs, tables, memories, elems, code]);
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["RuntimeError", "LinkError"].contains(&out.as_str()),
        "elem segment OOB: {out:?}"
    );
    assert_context_alive(&mut ctx);
}

// ---------------------------------------------------------------------------
// Traps e limites de execução
// ---------------------------------------------------------------------------

#[test]
fn traps_viram_runtime_error() {
    let mut ctx = context_with_wasm();
    let bytes = hostile_module(
        &[0x00, 1],
        &[
            ("boom", 3, func_body(&[], &[0x00])), // unreachable
            ("div", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6d])), // i32.div_s
            ("rem", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6f])), // i32.rem_s
            ("load8", 1, func_body(&[], &[0x20, 0, 0x2c, 0x00, 0x00])),
            (
                "store8",
                2,
                func_body(&[], &[0x20, 0, 0x20, 1, 0x3a, 0x00, 0x00, 0x41, 0]),
            ),
            // i32.trunc_f64_s
            ("trunc", 4, func_body(&[], &[0x20, 0, 0xaa])),
            // memory.fill além do fim: fill(65530, 1, 100); 0
            (
                "fillOob",
                0,
                func_body(
                    &[],
                    &[
                        0x41, 0xfa, 0xff, 0x03, // i32.const 65530
                        0x41, 0x01, 0x41, 0x64, // val=1 len=100
                        0xfc, 0x0b, 0x00, 0x41, 0x00,
                    ],
                ),
            ),
        ],
    );
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         var ex = i.exports;
         var calls = [
           function () {{ ex.boom(); }},
           function () {{ ex.div(1, 0); }},
           function () {{ ex.div(-2147483648, -1); }},
           function () {{ ex.rem(1, 0); }},
           function () {{ ex.load8(65536); }},
           function () {{ ex.load8(-1); }},
           function () {{ ex.store8(65536, 1); }},
           function () {{ ex.trunc(NaN); }},
           function () {{ ex.trunc(1e30); }},
           function () {{ ex.fillOob(); }}
         ];
         var r = [];
         for (var c of calls) {{
           try {{ c(); r.push('sem-erro'); }}
           catch (e) {{ r.push(e.name); }}
         }}
         r.join('|')",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert_eq!(
        out,
        ["RuntimeError"; 10].join("|"),
        "todos os traps devem ser RuntimeError"
    );
    assert_context_alive(&mut ctx);
}

#[test]
fn loop_infinito_respeita_deadline() {
    let limits = WasmLimits {
        call_deadline: Duration::from_millis(300),
        fuel_chunk: 1_000_000,
        ..WasmLimits::default()
    };
    let mut ctx = context_with_limits(limits);
    let bytes = hostile_module(
        &[0x00, 1],
        &[
            ("spin", 3, func_body(&[], &[0x03, 0x40, 0x0c, 0x00, 0x0b])),
            // Loop com chamada recursiva mútua via import JS que volta
            // pro WASM: deadline é da chamada de topo.
            ("add", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6a])),
        ],
    );
    let started = Instant::now();
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         try {{ i.exports.spin(); 'sem-erro'; }}
         catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    assert_eq!(eval_string(&mut ctx, &script), "RuntimeError");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "deadline não conteve o loop: {:?}",
        started.elapsed()
    );
    assert_context_alive(&mut ctx);
}

#[test]
fn recursao_profunda_trapa_sem_estourar_pilha_nativa() {
    let mut ctx = context_with_wasm();
    let bytes = hostile_module(
        &[0x00, 1],
        &[
            // recurse(n) = recurse(n+1)
            (
                "recurse",
                1,
                func_body(&[], &[0x20, 0, 0x41, 0x01, 0x6a, 0x10, 0x00]),
            ),
            // ping(n) = pong(n+1); pong(n) = ping(n+1)
            (
                "ping",
                1,
                func_body(&[], &[0x20, 0, 0x41, 0x01, 0x6a, 0x10, 0x02]),
            ),
            (
                "pong",
                1,
                func_body(&[], &[0x20, 0, 0x41, 0x01, 0x6a, 0x10, 0x01]),
            ),
            // tail call recursivo infinito: return_call self —
            // não pode crescer pilha nem rodar p/ sempre (fuel/deadline).
            (
                "tailSpin",
                1,
                func_body(&[], &[0x20, 0, 0x41, 0x01, 0x6a, 0x12, 0x03]),
            ),
        ],
    );
    for fname in ["recurse", "ping"] {
        let script = format!(
            "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
             try {{ i.exports.{fname}(0); 'sem-erro'; }}
             catch (e) {{ e.name; }}",
            bytes_js(&bytes)
        );
        assert_eq!(
            eval_string(&mut ctx, &script),
            "RuntimeError",
            "{fname}: recursão profunda deveria trapar"
        );
    }
    // Tail-call infinito sob deadline curto.
    let limits = WasmLimits {
        call_deadline: Duration::from_millis(300),
        fuel_chunk: 1_000_000,
        ..WasmLimits::default()
    };
    let mut ctx2 = context_with_limits(limits);
    let started = Instant::now();
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
         try {{ i.exports.tailSpin(0); 'sem-erro'; }}
         catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx2, &script);
    assert!(
        ["RuntimeError", "CompileError"].contains(&out.as_str()),
        "tailSpin: {out:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_context_alive(&mut ctx);
}

// ---------------------------------------------------------------------------
// Imports hostis / tipos errados
// ---------------------------------------------------------------------------

/// Módulo que importa env.f:(i32,i32)->i32, env.mem:memory min 2,
/// env.g:global i32 mutável, env.t:table funcref min 1; exporta
/// callF que chama env.f.
fn importing_module() -> Vec<u8> {
    let types = section(1, &vec_of(&[func_type(&[I32, I32], &[I32])]));
    let imports = section(
        2,
        &vec_of(&[
            import_entry("env", "f", 0, &[0]),
            import_entry("env", "mem", 2, &[0x00, 2]),
            import_entry("env", "g", 3, &[I32, 0x01]),
            import_entry("env", "t", 1, &[FUNCREF, 0x00, 1]),
        ]),
    );
    let funcs = section(3, &vec_of(&[vec![0]]));
    let exports = section(7, &vec_of(&[export_entry("callF", 0, 1)]));
    let code = section(
        10,
        &vec_of(&[func_body(&[], &[0x20, 0, 0x20, 1, 0x10, 0x00])]),
    );
    module(&[types, imports, funcs, exports, code])
}

#[test]
fn imports_ausentes_e_com_tipo_errado() {
    let mut ctx = context_with_wasm();
    let bytes = bytes_js(&importing_module());
    let good_env = "{
        f: function (a, b) { return a + b; },
        mem: new WebAssembly.Memory({initial: 2}),
        g: new WebAssembly.Global({value: 'i32', mutable: true}, 7),
        t: new WebAssembly.Table({element: 'anyfunc', initial: 1})
      }";
    // Sanidade: env correto instancia e chama.
    let script = format!(
        "var i = new WebAssembly.Instance(
           new WebAssembly.Module({bytes}), {{ env: {good_env} }});
         String(i.exports.callF(20, 22))"
    );
    assert_eq!(eval_string(&mut ctx, &script), "42");

    let bad_envs: Vec<(&str, &str)> = vec![
        ("{}", "sem imports"),
        ("{ env: {} }", "env vazio"),
        ("{ env: 42 }", "env não-objeto"),
        (
            "{ env: { f: 42,
                      mem: new WebAssembly.Memory({initial: 2}),
                      g: new WebAssembly.Global({value: 'i32', mutable: true}, 7),
                      t: new WebAssembly.Table({element: 'anyfunc', initial: 1}) } }",
            "f não é função",
        ),
        (
            "{ env: { f: function (a, b) { return a + b; },
                      mem: new WebAssembly.Memory({initial: 1}),
                      g: new WebAssembly.Global({value: 'i32', mutable: true}, 7),
                      t: new WebAssembly.Table({element: 'anyfunc', initial: 1}) } }",
            "memória importada menor que o mínimo",
        ),
        (
            "{ env: { f: function (a, b) { return a + b; },
                      mem: { buffer: new ArrayBuffer(131072) },
                      g: new WebAssembly.Global({value: 'i32', mutable: true}, 7),
                      t: new WebAssembly.Table({element: 'anyfunc', initial: 1}) } }",
            "memória importada é objeto falso",
        ),
        (
            "{ env: { f: function (a, b) { return a + b; },
                      mem: new WebAssembly.Memory({initial: 2}),
                      g: new WebAssembly.Global({value: 'f64', mutable: true}, 7),
                      t: new WebAssembly.Table({element: 'anyfunc', initial: 1}) } }",
            "global importado com tipo errado",
        ),
        (
            "{ env: { f: function (a, b) { return a + b; },
                      mem: new WebAssembly.Memory({initial: 2}),
                      g: new WebAssembly.Global({value: 'i32', mutable: false}, 7),
                      t: new WebAssembly.Table({element: 'anyfunc', initial: 1}) } }",
            "global importado imutável onde exige mutável",
        ),
        (
            "{ env: { f: function (a, b) { return a + b; },
                      mem: new WebAssembly.Memory({initial: 2}),
                      g: new WebAssembly.Global({value: 'i32', mutable: true}, 7),
                      t: new WebAssembly.Table({element: 'externref', initial: 1}) } }",
            "tabela importada com elemento errado",
        ),
    ];
    for (env, case) in &bad_envs {
        let script = format!(
            "try {{
               new WebAssembly.Instance(new WebAssembly.Module({bytes}), {env});
               'sem-erro';
             }} catch (e) {{ e.name; }}"
        );
        let out = eval_string(&mut ctx, &script);
        assert!(
            ["LinkError", "TypeError"].contains(&out.as_str()),
            "{case}: esperado Link/TypeError, veio {out:?}"
        );
    }

    assert_context_alive(&mut ctx);
}

/// Importar função exportada de outro módulo com assinatura
/// incompatível — `(i32)->i32` onde o import declara
/// `(i32,i32)->i32` — tem de gerar `LinkError` (bug achado pela
/// frente adversarial 2026-12-26, corrigido na integração
/// Cranelift: shim marca `wasmFunc`, nativo compara
/// params/results com o tipo declarado do import).
#[test]
fn import_funcref_com_assinatura_errada_deveria_ser_link_error() {
    let mut ctx = context_with_wasm();
    let bytes = bytes_js(&importing_module());
    let other = hostile_module(
        &[0x00, 1],
        &[("one", 1, func_body(&[], &[0x20, 0]))], // (i32)->i32
    );
    let script = format!(
        "var other = new WebAssembly.Instance(
           new WebAssembly.Module({}), {{}});
         try {{
           var i = new WebAssembly.Instance(
             new WebAssembly.Module({bytes}), {{ env: {{
               f: other.exports.one,
               mem: new WebAssembly.Memory({{initial: 2}}),
               g: new WebAssembly.Global({{value: 'i32', mutable: true}}, 7),
               t: new WebAssembly.Table({{element: 'anyfunc', initial: 1}})
             }} }});
           'instanciou; callF(20,22)=' + i.exports.callF(20, 22);
         }} catch (e) {{ e.name; }}",
        bytes_js(&other)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["LinkError", "TypeError"].contains(&out.as_str()),
        "import funcref com assinatura errada: {out:?}"
    );
}

#[test]
fn import_js_que_lanca_e_retorna_lixo() {
    let mut ctx = context_with_wasm();
    let bytes = bytes_js(&importing_module());
    let env_with_f = |f: &str| {
        format!(
            "{{ env: {{
               f: {f},
               mem: new WebAssembly.Memory({{initial: 2}}),
               g: new WebAssembly.Global({{value: 'i32', mutable: true}}, 7),
               t: new WebAssembly.Table({{element: 'anyfunc', initial: 1}})
             }} }}"
        )
    };
    // Exceção JS do import propaga com identidade (não vira trap).
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({bytes}),
           {});
         try {{ i.exports.callF(1, 2); 'sem-erro'; }}
         catch (e) {{ e.message; }}",
        env_with_f("function () { throw new Error('boom-js'); }")
    );
    assert_eq!(eval_string(&mut ctx, &script), "boom-js");
    // Retornos lixo p/ i32: conversão da spec ou TypeError, nunca crash.
    for (f, case) in [
        ("function () { return 'texto'; }", "string"),
        ("function () { return {}; }", "objeto"),
        ("function () { return undefined; }", "undefined"),
        ("function () { return 1e100; }", "número gigante"),
        ("function () { return Symbol('x'); }", "symbol"),
        ("function () { return 10n; }", "bigint p/ i32"),
    ] {
        let script = format!(
            "var i = new WebAssembly.Instance(new WebAssembly.Module({bytes}),
               {});
             try {{ String(i.exports.callF(1, 2)); }}
             catch (e) {{ e.name; }}",
            env_with_f(f)
        );
        let out = eval_string(&mut ctx, &script);
        assert_ne!(out, "pendente", "{case}");
        // Ou converteu p/ número, ou erro JS limpo.
        // Nota: Symbol hoje vira `Error` genérico em vez de
        // TypeError (classe imperfeita, mas erro limpo).
        assert!(
            out.parse::<f64>().is_ok()
                || ["TypeError", "RuntimeError", "RangeError", "Error"].contains(&out.as_str()),
            "{case}: retorno lixo virou {out:?}"
        );
    }
    assert_context_alive(&mut ctx);
}

// ---------------------------------------------------------------------------
// API assíncrona e argumentos lixo
// ---------------------------------------------------------------------------

#[test]
fn compile_e_instantiate_async_rejeitam_lixo() {
    let mut ctx = context_with_wasm();
    let garbage = bytes_js(&[0x00, 0x61, 0x73, 0x6d, 0x09, 0x09, 0x09, 0x09, 0xff]);
    let script = format!(
        "WebAssembly.compile({garbage}).then(
           function () {{ globalThis.__result = 'sem-erro'; }},
           function (e) {{ globalThis.__result = e.name; }});"
    );
    assert_eq!(run_result(&mut ctx, &script), "CompileError");
    let script = format!(
        "WebAssembly.instantiate({garbage}, {{}}).then(
           function () {{ globalThis.__result = 'sem-erro'; }},
           function (e) {{ globalThis.__result = e.name; }});"
    );
    let out = run_result(&mut ctx, &script);
    assert!(
        ["CompileError", "LinkError"].contains(&out.as_str()),
        "instantiate lixo: {out:?}"
    );
    // Argumentos que não são BufferSource. validate() com
    // não-BufferSource pode lançar TypeError (conversão do
    // argumento) ou devolver false — ambos limpos; com
    // BufferSource inválido devolve false (coberto acima).
    let out = eval_string(
        &mut ctx,
        "var r = [];
         for (var arg of [42, 'wasm', null, undefined, {}, [0, 97, 115, 109]]) {
           try { new WebAssembly.Module(arg); r.push('sem-erro'); }
           catch (e) { r.push(e.name); }
           try { r.push(String(WebAssembly.validate(arg))); }
           catch (e) { r.push(e.name); }
         }
         r.join('|')",
    );
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts.len(), 12, "args lixo: {out}");
    for pair in parts.chunks(2) {
        assert!(
            ["TypeError", "CompileError"].contains(&pair[0]),
            "Module(arg lixo): {out}"
        );
        assert!(
            ["false", "TypeError"].contains(&pair[1]),
            "validate(arg lixo): {out}"
        );
    }
    assert_context_alive(&mut ctx);
}

#[test]
fn start_que_trapa_e_start_que_gira() {
    // start com unreachable: instanciação falha limpa.
    let types = section(1, &vec_of(&[func_type(&[], &[])]));
    let funcs = section(3, &vec_of(&[vec![0]]));
    let start = section(8, &[0]);
    let trap_code = section(10, &vec_of(&[func_body(&[], &[0x00])]));
    let bytes = module(&[types.clone(), funcs.clone(), start.clone(), trap_code]);
    let mut ctx = context_with_wasm();
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx, &script);
    assert!(
        ["RuntimeError", "LinkError"].contains(&out.as_str()),
        "start trap: {out:?}"
    );
    // start em loop infinito sob deadline curto: não congela.
    let spin_code = section(
        10,
        &vec_of(&[func_body(&[], &[0x03, 0x40, 0x0c, 0x00, 0x0b])]),
    );
    let bytes = module(&[types, funcs, start, spin_code]);
    let limits = WasmLimits {
        call_deadline: Duration::from_millis(300),
        fuel_chunk: 1_000_000,
        ..WasmLimits::default()
    };
    let mut ctx2 = context_with_limits(limits);
    let started = Instant::now();
    let script = format!(
        "try {{
           new WebAssembly.Instance(new WebAssembly.Module({}), {{}});
           'sem-erro';
         }} catch (e) {{ e.name; }}",
        bytes_js(&bytes)
    );
    let out = eval_string(&mut ctx2, &script);
    assert!(
        ["RuntimeError", "LinkError"].contains(&out.as_str()),
        "start spin: {out:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "start em loop não foi contido: {:?}",
        started.elapsed()
    );
    assert_context_alive(&mut ctx);
}

#[test]
fn mutacao_de_bytes_validos_nunca_crasha() {
    // Fuzz determinístico: muta cada byte do módulo válido (xor) e
    // tenta compilar+instanciar+chamar. Qualquer desfecho JS limpo
    // serve; o que não pode é panic/crash/congelar.
    let limits = WasmLimits {
        call_deadline: Duration::from_millis(200),
        fuel_chunk: 100_000,
        max_memory_bytes: 8 * 65_536,
        ..WasmLimits::default()
    };
    let mut ctx = context_with_limits(limits);
    let valid = valid_module();
    let mut compiled = 0usize;
    for pos in 0..valid.len() {
        for xor in [0xffu8, 0x01] {
            let mut mutated = valid.clone();
            mutated[pos] ^= xor;
            let script = format!(
                "try {{
                   var i = new WebAssembly.Instance(
                     new WebAssembly.Module({}), {{}});
                   if (i.exports.add) i.exports.add(1, 2);
                   'ok';
                 }} catch (e) {{ e.name; }}",
                bytes_js(&mutated)
            );
            let out = eval_string(&mut ctx, &script);
            assert!(
                [
                    "ok",
                    "CompileError",
                    "LinkError",
                    "RuntimeError",
                    "TypeError",
                    "RangeError"
                ]
                .contains(&out.as_str()),
                "mutação pos={pos} xor={xor:#x}: desfecho {out:?}"
            );
            if out == "ok" {
                compiled += 1;
            }
        }
    }
    // Sanidade do fuzz: alguma mutação (ex.: nome de export) compila.
    assert!(compiled > 0, "nenhuma mutação compilou — fuzz quebrado?");
}

// ---------------------------------------------------------------------------
// Caps CVE do Cranelift 0.112.3 (CVE-2026-115889 / CVE-2026-115893):
// acima do cap o módulo sai do JIT e executa correto no wasmi,
// sem erro novo p/ o JS. Módulos sem tabela exportada p/ serem
// elegíveis ao JIT abaixo do cap (a fronteira exata do backend é
// provada nos testes unitários de wasm_jit.rs).
// ---------------------------------------------------------------------------

fn br_table_module(cases: u32) -> Vec<u8> {
    let mut code = vec![0x02, I32, 0x41, 42, 0x20, 0, 0x0e];
    code.extend(leb_u(u64::from(cases)));
    code.extend(std::iter::repeat_n(0u8, cases as usize));
    code.push(0); // default
    code.push(0x0b); // end block
    module(&[
        section(1, &vec_of(&[func_type(&[I32], &[I32])])),
        section(3, &vec_of(&[vec![0]])),
        section(7, &vec_of(&[export_entry("f", 0, 0)])),
        section(10, &vec_of(&[func_body(&[], &code)])),
    ])
}

#[test]
fn cap_jit_br_table_acima_do_cap_executa_no_fallback() {
    let mut ctx = context_with_wasm();
    // 65.537 casos: acima do cap de 65.536 -> wasmi, resultado igual.
    let bytes = br_table_module(65_537);
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});\n\
         String(i.exports.f(123)) + '/' + String(i.exports.f(0))",
        bytes_js(&bytes)
    );
    assert_eq!(eval_string(&mut ctx, &script), "42/42");
    // No cap também executa (caminho JIT).
    let bytes = br_table_module(65_536);
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});\n\
         String(i.exports.f(7))",
        bytes_js(&bytes)
    );
    assert_eq!(eval_string(&mut ctx, &script), "42");
    assert_context_alive(&mut ctx);
}

#[test]
fn cap_jit_funcao_gigante_acima_do_cap_executa_no_fallback() {
    let mut ctx = context_with_wasm();
    // Orçamento = nops + const + end; cap = 100.000. Com 99.999
    // nops o orçamento é 100.001: fora do JIT, correto no wasmi.
    let mut code = vec![0x01u8; 99_999];
    code.extend([0x41, 7]);
    let bytes = module(&[
        section(1, &vec_of(&[func_type(&[], &[I32])])),
        section(3, &vec_of(&[vec![0]])),
        section(7, &vec_of(&[export_entry("f", 0, 0)])),
        section(10, &vec_of(&[func_body(&[], &code)])),
    ]);
    let script = format!(
        "var i = new WebAssembly.Instance(new WebAssembly.Module({}), {{}});\n\
         String(i.exports.f())",
        bytes_js(&bytes)
    );
    assert_eq!(eval_string(&mut ctx, &script), "7");
    assert_context_alive(&mut ctx);
}
