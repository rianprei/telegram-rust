//! Bench reproduzível do motor WASM (baseline wasmi vs futuro Cranelift).
//!
//! ```text
//! cargo run --release -p telegram-miniapp --example bench_wasm
//! BENCH_REPS=7 BENCH_WARMUP=1 BENCH_SCALE=1.0 TG_WASM_BACKEND=wasmi \
//!   cargo run --release -p telegram-miniapp --example bench_wasm
//! BENCH_ONLY=scan cargo run --release -p telegram-miniapp --example bench_wasm
//! ```
//!
//! Metodologia (ver `docs/CRANELIFT-BENCH.md` na raiz do repo):
//! - Exercita a API pública de produção: página JS Boa +
//!   `telegram_miniapp::wasm::install_webassembly` (mesmo padrão dos
//!   testes `#[ignore]` de `src/wasm.rs`). Setup (decode dos bytes,
//!   compile, instantiate, fill do heap) fica FORA do tempo; só a
//!   chamada da carga é cronometrada com `Instant` no Rust.
//! - Módulos WASM gerados aqui, bytes montados à mão (sem `wat`/
//!   `wasm-encoder`: nenhuma dependência nova). Os bytes vão p/ o JS
//!   em base64 e são decodificados no setup (não cronometrado).
//! - 1 warmup + N repetições (default 7); reporta mediana/min/max.
//!   O resultado (checksum) de cada repetição é conferido: todas as
//!   repetições têm de devolver o mesmo valor, senão o bench aborta
//!   (carga errada/dead-code não vira número).
//! - Contextos separados p/ não contaminar: dispatch roda sem
//!   `memory.buffer` exposto (senão cada chamada pagaria a sync do
//!   heap); heap/scan expõem o buffer de 1 MiB (1 chamada/rep, sync
//!   incluída e declarada); o módulo grande nunca expõe o buffer.
//!
//! ## Seleção de backend (wasmi vs Cranelift)
//!
//! A integração do Cranelift (`src/wasm_jit.rs`) expõe o env
//! `TG_WASM_JIT=0` p/ desligar o JIT e cair no wasmi (lido na
//! compilação de cada módulo). Este harness traduz
//! `TG_WASM_BACKEND=wasmi|cranelift` (default `wasmi`, p/ baseline
//! reproduzível) p/ esse env na função `install` — único ponto de
//! troca. Pedir backend desconhecido aborta (não finge que mediu).
//! Comparação: rode 2x, uma com cada valor, mesmo `BENCH_*`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use boa_engine::{Context, JsValue, Source};
use telegram_miniapp::wasm::install_webassembly;

// ---------------------------------------------------------------------------
// Encoder mínimo de binário WASM (mesmo espírito do encoder dos testes
// de src/wasm.rs; duplicado aqui porque example não acessa `mod tests`).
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

fn leb_s(mut value: i64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        let sign = byte & 0x40 != 0;
        if (value == 0 && !sign) || (value == -1 && sign) {
            out.push(byte);
            break;
        }
        byte |= 0x80;
        out.push(byte);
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

/// Builder de código WASM (só os opcodes usados nas cargas).
#[derive(Default)]
struct Code(Vec<u8>);

impl Code {
    fn op(&mut self, opcode: u8) -> &mut Self {
        self.0.push(opcode);
        self
    }
    fn local_get(&mut self, index: u32) -> &mut Self {
        self.op(0x20).0.extend(leb_u(u64::from(index)));
        self
    }
    fn local_set(&mut self, index: u32) -> &mut Self {
        self.op(0x21).0.extend(leb_u(u64::from(index)));
        self
    }
    fn i32_const(&mut self, value: i32) -> &mut Self {
        self.op(0x41).0.extend(leb_s(i64::from(value)));
        self
    }
    fn call(&mut self, func: u32) -> &mut Self {
        self.op(0x10).0.extend(leb_u(u64::from(func)));
        self
    }
    /// `block { loop { if local_i >= local_n { br 1 } <body> i+=1; br 0 } }`
    /// O corpo é emitido pelo chamador entre `loop_head` e `loop_tail`.
    fn loop_head(&mut self, local_i: u32, local_n: u32) -> &mut Self {
        self.op(0x02).op(0x40); // block
        self.op(0x03).op(0x40); // loop
        self.local_get(local_i).local_get(local_n).op(0x4e); // i32.ge_s
        self.op(0x0d).op(0x01); // br_if 1
        self
    }
    fn loop_tail(&mut self, local_i: u32) -> &mut Self {
        self.local_get(local_i)
            .i32_const(1)
            .op(0x6a)
            .local_set(local_i);
        self.op(0x0c).op(0x00); // br 0
        self.op(0x0b).op(0x0b); // end loop, end block
        self
    }
    fn finish(self) -> Vec<u8> {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Módulo A: cargas de compute/memória/dispatch.
// Funções: 0=env.hostAdd(import) 1=add 2=fib 3=arith 4=heap 5=scan
//          6=callHostLoop 7=resetHeap. Memória: 16 páginas (1 MiB).
// ---------------------------------------------------------------------------

const MEM_BYTES: i32 = 16 * 65_536;

fn module_a() -> Vec<u8> {
    // Tipos: 0:(i32,i32)->i32 1:(i32)->i32 2:(i32,i32,i32)->i32 3:()->()
    let types = section(
        1,
        &vec_of(&[
            func_type(&[I32, I32], &[I32]),
            func_type(&[I32], &[I32]),
            func_type(&[I32, I32, I32], &[I32]),
            func_type(&[], &[]),
        ]),
    );
    let mut import = name("env");
    import.extend(name("hostAdd"));
    import.push(0); // kind func
    import.push(0); // tipo 0
    let imports = section(2, &vec_of(&[import]));
    // add(0) fib(1) arith(1) heap(1) scan(2) callHostLoop(1) resetHeap(3)
    let funcs = section(
        3,
        &vec_of(&[
            vec![0],
            vec![1],
            vec![1],
            vec![1],
            vec![2],
            vec![1],
            vec![3],
        ]),
    );
    let memories = section(5, &vec_of(&[vec![0x01, 16, 16]]));
    let exports = section(
        7,
        &vec_of(&[
            export_entry("add", 0, 1),
            export_entry("fib", 0, 2),
            export_entry("arith", 0, 3),
            export_entry("heap", 0, 4),
            export_entry("scan", 0, 5),
            export_entry("callHostLoop", 0, 6),
            export_entry("resetHeap", 0, 7),
            export_entry("memory", 2, 0),
        ]),
    );

    // add(a, b) = a + b
    let mut add = Code::default();
    add.local_get(0).local_get(1).op(0x6a);

    // fib(n) = n<2 ? n : fib(n-1) + fib(n-2)   (recursão + call)
    let mut fib = Code::default();
    fib.local_get(0).i32_const(2).op(0x48); // i32.lt_s
    fib.op(0x04).op(I32); // if (result i32)
    fib.local_get(0);
    fib.op(0x05); // else
    fib.local_get(0).i32_const(1).op(0x6b).call(2);
    fib.local_get(0).i32_const(2).op(0x6b).call(2);
    fib.op(0x6a).op(0x0b);

    // arith(n): acc=1; for i in 0..n { acc = (acc*33) ^ (i + (acc>>7)) }
    // Locais: 0=n 1=acc 2=i
    let mut arith = Code::default();
    arith.i32_const(1).local_set(1);
    arith.loop_head(2, 0);
    arith.local_get(1).i32_const(33).op(0x6c); // acc*33
    arith
        .local_get(2)
        .local_get(1)
        .i32_const(7)
        .op(0x76)
        .op(0x6a); // i + (acc>>u 7)
    arith.op(0x73).local_set(1); // xor -> acc
    arith.loop_tail(2);
    arith.local_get(1);

    // heap(n): read-modify-write i32 em endereço pseudo-aleatório
    // alinhado dentro de 1 MiB. Locais: 0=n 1=acc 2=i 3=addr 4=v
    let mut heap = Code::default();
    heap.loop_head(2, 0);
    // addr = ((i * 2654435761) >>u 8) & 0xFFFFC
    heap.local_get(2)
        .i32_const(2_654_435_761u32 as i32)
        .op(0x6c);
    heap.i32_const(8)
        .op(0x76)
        .i32_const(0x000f_fffc)
        .op(0x71)
        .local_set(3);
    // v = load(addr) * 31 + i ^ acc
    heap.local_get(3).op(0x28).op(0x02).op(0x00); // i32.load align=2 offset=0
    heap.i32_const(31)
        .op(0x6c)
        .local_get(2)
        .op(0x6a)
        .local_get(1)
        .op(0x73);
    heap.local_set(4);
    // store(addr, v); acc += v >>u 3
    heap.local_get(3).local_get(4).op(0x36).op(0x02).op(0x00); // i32.store
    heap.local_get(1)
        .local_get(4)
        .i32_const(3)
        .op(0x76)
        .op(0x6a)
        .local_set(1);
    heap.loop_tail(2);
    heap.local_get(1);

    // scan(ptr, len, rounds): ver scan_body().
    let scan = scan_body();

    // callHostLoop(n): acc += env.hostAdd(i, acc & 7)  (import JS por iteração)
    // Locais: 0=n 1=acc 2=i
    let mut host_loop = Code::default();
    host_loop.loop_head(2, 0);
    host_loop.local_get(1);
    host_loop
        .local_get(2)
        .local_get(1)
        .i32_const(7)
        .op(0x71)
        .call(0);
    host_loop.op(0x6a).local_set(1);
    host_loop.loop_tail(2);
    host_loop.local_get(1);

    // resetHeap(): memory.fill(0, 0, 1MiB) — estado determinístico
    // entre repetições da carga heap (fora do tempo).
    let mut reset = Code::default();
    reset.i32_const(0).i32_const(0).i32_const(MEM_BYTES);
    reset.op(0xfc).op(0x0b).op(0x00); // memory.fill 0

    let bodies = vec![
        func_body(&[], &add.finish()),
        func_body(&[], &fib.finish()),
        func_body(&[(2, I32)], &arith.finish()),
        func_body(&[(4, I32)], &heap.finish()),
        func_body(&[(5, I32)], &scan),
        func_body(&[(2, I32)], &host_loop.finish()),
        func_body(&[], &reset.finish()),
    ];
    let code = section(10, &vec_of(&bodies));

    let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    module.extend(types);
    module.extend(imports);
    module.extend(funcs);
    module.extend(memories);
    module.extend(exports);
    module.extend(code);
    module
}

/// Corpo do `scan` com local temporário p/ a soma de estruturais.
/// Locais: 0=ptr 1=len 2=rounds 3=acc 4=r 5=i 6=b 7=tok
fn scan_body() -> Vec<u8> {
    let mut scan = Code::default();
    scan.i32_const(0x811c_9dc5u32 as i32).local_set(3);
    scan.loop_head(4, 2);
    scan.i32_const(0).local_set(5);
    scan.loop_head(5, 1);
    scan.local_get(0).local_get(5).op(0x6a);
    scan.op(0x2c).op(0x00).op(0x00); // i32.load8_u
    scan.local_set(6);
    // acc = (acc ^ b) * 16777619
    scan.local_get(3).local_get(6).op(0x73);
    scan.i32_const(16_777_619).op(0x6c).local_set(3);
    // tok = (b=='"') + (b=='{') + (b==':')
    scan.local_get(6).i32_const(34).op(0x46);
    scan.local_get(6).i32_const(123).op(0x46).op(0x6a);
    scan.local_get(6).i32_const(58).op(0x46).op(0x6a);
    scan.local_set(7);
    // acc += tok << 8
    scan.local_get(3)
        .local_get(7)
        .i32_const(8)
        .op(0x74)
        .op(0x6a)
        .local_set(3);
    scan.loop_tail(5);
    scan.loop_tail(4);
    scan.local_get(3);
    scan.finish()
}

// ---------------------------------------------------------------------------
// Módulo grande sintético tipo Unity single-thread: N funções
// exportadas distintas (corpo de mistura + load), tabela de 2048
// entradas p/ call_indirect rotativo, memória de 16 MiB (256 páginas,
// nunca exposta ao JS) e `run(n)` com loop pesado chamando via tabela.
// ---------------------------------------------------------------------------

const BIG_FUNCS: usize = 2000;
const BIG_TABLE: usize = 2048;

fn module_big() -> Vec<u8> {
    let types = section(1, &vec_of(&[func_type(&[I32], &[I32])]));
    let mut funcs: Vec<Vec<u8>> = vec![vec![0]; BIG_FUNCS];
    funcs.push(vec![0]); // run
    let funcs = section(3, &vec_of(&funcs));
    let mut table = vec![FUNCREF, 0x00]; // funcref, sem máximo
    table.extend(leb_u(BIG_TABLE as u64));
    let tables = section(4, &vec_of(&[table]));
    // memória min=max=256 páginas
    let memories = section(5, &vec_of(&[vec![0x01, 0x80, 0x02, 0x80, 0x02]]));
    let mut exports: Vec<Vec<u8>> = (0..BIG_FUNCS)
        .map(|i| export_entry(&format!("f{i}"), 0, i as u32))
        .collect();
    exports.push(export_entry("run", 0, BIG_FUNCS as u32));
    exports.push(export_entry("memory", 2, 0));
    let exports = section(7, &vec_of(&exports));
    // Elem ativo: table[i] = f(i % BIG_FUNCS)
    let mut elem = vec![0x00, 0x41, 0x00, 0x0b];
    let entries: Vec<Vec<u8>> = (0..BIG_TABLE)
        .map(|i| leb_u((i % BIG_FUNCS) as u64))
        .collect();
    elem.extend(vec_of(&entries));
    let elems = section(9, &vec_of(&[elem]));

    let mut bodies: Vec<Vec<u8>> = Vec::with_capacity(BIG_FUNCS + 1);
    for i in 0..BIG_FUNCS {
        // f_i(x): mistura com constante própria + load em endereço
        // próprio (heap de 16 MiB, zeros) — corpo não-trivial p/
        // compile/JIT não colapsar funções idênticas.
        let mut code = Code::default();
        code.local_get(0)
            .i32_const((i as i32).wrapping_mul(2_654_435_761u32 as i32));
        code.op(0x73); // xor
        for round in 0..4 {
            code.i32_const(33 + round).op(0x6c); // * (33+round)
            code.local_get(0).i32_const(5 + round).op(0x76).op(0x73); // ^ (x >>u)
            code.i32_const((i as i32) ^ (round * 0x9e37)).op(0x6a); // + const
        }
        // ^ load32(addr_i)  (addr alinhado, dentro dos 16 MiB)
        code.i32_const(((i * 4096) % (16 * 1024 * 1024 - 4096)) as i32);
        code.op(0x28).op(0x02).op(0x00).op(0x73);
        bodies.push(func_body(&[], &code.finish()));
    }
    // run(n): acc=1; for i in 0..n { acc = table[i & 2047](acc ^ i) }
    // Locais: 0=n 1=acc 2=i
    let mut run = Code::default();
    run.i32_const(1).local_set(1);
    run.loop_head(2, 0);
    run.local_get(1).local_get(2).op(0x73); // acc ^ i
    run.local_get(2).i32_const((BIG_TABLE - 1) as i32).op(0x71); // i & 2047
    run.op(0x11).op(0x00).op(0x00); // call_indirect tipo 0 tabela 0
    run.local_set(1);
    run.loop_tail(2);
    run.local_get(1);
    bodies.push(func_body(&[(2, I32)], &run.finish()));
    let code = section(10, &vec_of(&bodies));

    let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    module.extend(types);
    module.extend(funcs);
    module.extend(tables);
    module.extend(memories);
    module.extend(exports);
    module.extend(elems);
    module.extend(code);
    module
}

// ---------------------------------------------------------------------------
// Transporte dos bytes p/ o JS (base64, decode no setup não cronometrado)
// ---------------------------------------------------------------------------

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            u32::from(chunk[0]),
            u32::from(*chunk.get(1).unwrap_or(&0)),
            u32::from(*chunk.get(2).unwrap_or(&0)),
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

const B64_JS: &str = "function __b64(s){var A='ABCDEFGHIJKLMNOPQRSTUVWXYZ\
abcdefghijklmnopqrstuvwxyz0123456789+/';var m={};for(var i=0;i<64;i++)m[A[i]]=i;\
var pad=s.endsWith('==')?2:(s.endsWith('=')?1:0);\
var out=new Uint8Array(s.length/4*3-pad);var o=0;\
for(var i=0;i<s.length;i+=4){var n=((m[s[i]]||0)<<18)|((m[s[i+1]]||0)<<12)|\
((m[s[i+2]]||0)<<6)|(m[s[i+3]]||0);\
if(o<out.length)out[o++]=(n>>16)&255;\
if(o<out.length)out[o++]=(n>>8)&255;\
if(o<out.length)out[o++]=n&255;}return out;}";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// PONTO DE TROCA DE BACKEND: traduz `TG_WASM_BACKEND` p/ o env
/// `TG_WASM_JIT` que a integração lê ao compilar cada módulo
/// (`0` = wasmi puro; ausente/`1` = Cranelift com fallback wasmi).
/// Chamado antes de qualquer compilação no contexto.
fn install(ctx: &mut Context, backend: &str) {
    match backend {
        "wasmi" => std::env::set_var("TG_WASM_JIT", "0"),
        "cranelift" => std::env::set_var("TG_WASM_JIT", "1"),
        other => panic!(
            "TG_WASM_BACKEND={other}: use wasmi|cranelift \
             (ver docs/CRANELIFT-BENCH.md)"
        ),
    }
    install_webassembly(ctx).expect("instalar WebAssembly");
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

fn context_with_module(backend: &str, bytes: &[u8], imports_js: &str) -> Context {
    let mut ctx = Context::default();
    install(&mut ctx, backend);
    let setup = format!(
        "{B64_JS}\nvar bytes = __b64('{}');\n\
         var module = new WebAssembly.Module(bytes);\n\
         var instance = new WebAssembly.Instance(module, {imports_js});\n\
         globalThis.__ex = instance.exports;\n'ok'",
        base64(bytes)
    );
    let out = eval_string(&mut ctx, &setup);
    assert_eq!(out, "ok", "setup do módulo");
    ctx
}

struct Row {
    name: &'static str,
    detail: String,
    units_per_rep: f64,
    unit: &'static str,
    median_ms: f64,
    min_ms: f64,
    max_ms: f64,
    result: String,
}

/// Mede `run` (cronometrado) com `before` fora do tempo antes de cada
/// repetição (reset de estado). Todas as repetições têm de devolver o
/// mesmo checksum.
struct MeasureCfg {
    name: &'static str,
    detail: String,
    units_per_rep: f64,
    unit: &'static str,
    reps: usize,
    warmup: usize,
}

fn measure(cfg: MeasureCfg, mut before: impl FnMut(), mut run: impl FnMut() -> String) -> Row {
    let MeasureCfg {
        name,
        detail,
        units_per_rep,
        unit,
        reps,
        warmup,
    } = cfg;
    let mut expected: Option<String> = None;
    let mut check = |result: String| match &expected {
        None => expected = Some(result),
        Some(want) => assert_eq!(&result, want, "{name}: checksum divergiu entre reps"),
    };
    for _ in 0..warmup {
        before();
        check(run());
    }
    let mut times_ms: Vec<f64> = Vec::with_capacity(reps);
    for _ in 0..reps {
        before();
        let started = Instant::now();
        let result = run();
        times_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        check(result);
    }
    times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_ms = if reps % 2 == 1 {
        times_ms[reps / 2]
    } else {
        (times_ms[reps / 2 - 1] + times_ms[reps / 2]) / 2.0
    };
    Row {
        name,
        detail,
        units_per_rep,
        unit,
        median_ms,
        min_ms: times_ms[0],
        max_ms: times_ms[reps - 1],
        result: expected.unwrap_or_default(),
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let backend = std::env::var("TG_WASM_BACKEND").unwrap_or_else(|_| "wasmi".to_string());
    let reps = env_usize("BENCH_REPS", 7).max(1);
    let warmup = env_usize("BENCH_WARMUP", 1);
    let scale: f64 = std::env::var("BENCH_SCALE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);
    let only = std::env::var("BENCH_ONLY").unwrap_or_default();
    let scaled = |base: i64| -> i64 { ((base as f64 * scale) as i64).max(1) };

    let bytes_a = module_a();
    let bytes_big = module_big();
    println!(
        "bench_wasm backend={backend} reps={reps} warmup={warmup} scale={scale} \
         modulo_a={}B modulo_grande={}B ({} funcs)",
        bytes_a.len(),
        bytes_big.len(),
        BIG_FUNCS
    );

    let mut rows: Vec<Row> = Vec::new();
    let push = |row: Row, rows: &mut Vec<Row>| {
        println!(
            "{}: mediana {:.3} ms (min {:.3} / max {:.3}) checksum={}",
            row.name, row.median_ms, row.min_ms, row.max_ms, row.result
        );
        rows.push(row);
    };
    let wanted = |name: &str| only.is_empty() || name.contains(&only);

    // -- Compute + dispatch (buffer NÃO exposto) ---------------------------
    if wanted("fib") || wanted("arith") || wanted("dispatch") {
        let ctx = Rc::new(RefCell::new(context_with_module(
            &backend,
            &bytes_a,
            "{ env: { hostAdd: function (a, b) { return a * 100 + b; } } }",
        )));
        let run_js = |ctx: &Rc<RefCell<Context>>, script: String| {
            let ctx = Rc::clone(ctx);
            move || eval_string(&mut ctx.borrow_mut(), &script)
        };

        if wanted("fib") {
            let row = measure(
                MeasureCfg {
                    name: "fib_recursivo",
                    detail: "fib(28), ~1,03M chamadas recursivas".into(),
                    units_per_rep: 1_028_457.0,
                    unit: "chamada",
                    reps,
                    warmup,
                },
                || {},
                run_js(&ctx, "String(globalThis.__ex.fib(28))".into()),
            );
            assert_eq!(row.result, "317811", "fib(28)");
            push(row, &mut rows);
        }
        if wanted("arith") {
            let n = scaled(5_000_000);
            let row = measure(
                MeasureCfg {
                    name: "loop_aritmetico",
                    detail: format!("arith({n}): acc=(acc*33)^(i+(acc>>7))"),
                    units_per_rep: n as f64,
                    unit: "iter",
                    reps,
                    warmup,
                },
                || {},
                run_js(&ctx, format!("String(globalThis.__ex.arith({n}))")),
            );
            push(row, &mut rows);
        }
        if wanted("dispatch_export") {
            let n = scaled(50_000);
            let script = format!(
                "var acc = 0; for (var i = 0; i < {n}; i++) \
                 acc += globalThis.__ex.add(i, 1); String(acc)"
            );
            let row = measure(
                MeasureCfg {
                    name: "dispatch_export_js_wasm",
                    detail: format!("{n} chamadas JS->WASM add(i,1) em loop JS (Boa)"),
                    units_per_rep: n as f64,
                    unit: "chamada",
                    reps,
                    warmup,
                },
                || {},
                run_js(&ctx, script),
            );
            let want: i64 = (0..n).map(|i| i + 1).sum();
            assert_eq!(row.result, want.to_string(), "soma dispatch export");
            push(row, &mut rows);
        }
        if wanted("dispatch_import") {
            let n = scaled(20_000);
            let row = measure(
                MeasureCfg {
                    name: "dispatch_import_wasm_js",
                    detail: format!("callHostLoop({n}): 1 import JS hostAdd por iteração"),
                    units_per_rep: n as f64,
                    unit: "chamada",
                    reps,
                    warmup,
                },
                || {},
                run_js(&ctx, format!("String(globalThis.__ex.callHostLoop({n}))")),
            );
            push(row, &mut rows);
        }
    }

    // -- Memória (buffer de 1 MiB exposto; sync incluída, 1-2 calls/rep) --
    if wanted("heap") || wanted("scan") {
        let ctx = Rc::new(RefCell::new(context_with_module(
            &backend,
            &bytes_a,
            "{ env: { hostAdd: function (a, b) { return a * 100 + b; } } }",
        )));
        // Preenche o heap com padrão JSON-ish (setup, fora do tempo).
        let fill = "var heap = new Uint8Array(globalThis.__ex.memory.buffer); \
                    var pat = '{\"id\":12345,\"name\":\"item\",\"ok\":true,\"vals\":[1,2,3]},'; \
                    for (var i = 0; i < heap.length; i++) \
                      heap[i] = pat.charCodeAt(i % pat.length); 'ok'";
        assert_eq!(eval_string(&mut ctx.borrow_mut(), fill), "ok");

        if wanted("scan") {
            let rounds = scaled(8);
            let row = measure(
                MeasureCfg {
                    name: "scan_jsonish",
                    detail: format!(
                        "scan(0, 1MiB, {rounds}): FNV + estruturais sobre buffer JSON-ish"
                    ),
                    units_per_rep: (MEM_BYTES as f64) * (rounds as f64),
                    unit: "byte",
                    reps,
                    warmup,
                },
                || {},
                {
                    let ctx = Rc::clone(&ctx);
                    move || {
                        eval_string(
                            &mut ctx.borrow_mut(),
                            &format!("String(globalThis.__ex.scan(0, {MEM_BYTES}, {rounds}))"),
                        )
                    }
                },
            );
            push(row, &mut rows);
        }
        if wanted("heap") {
            let n = scaled(1_000_000);
            let row = measure(
                MeasureCfg {
                    name: "heap_load_store",
                    detail: format!(
                        "heap({n}): load/store i32 pseudo-aleatório em 1 MiB (reset fora do tempo)"
                    ),
                    units_per_rep: n as f64,
                    unit: "iter",
                    reps,
                    warmup,
                },
                {
                    let ctx = Rc::clone(&ctx);
                    move || {
                        eval_string(&mut ctx.borrow_mut(), "globalThis.__ex.resetHeap(); 'ok'");
                    }
                },
                {
                    let ctx = Rc::clone(&ctx);
                    move || {
                        eval_string(
                            &mut ctx.borrow_mut(),
                            &format!("String(globalThis.__ex.heap({n}))"),
                        )
                    }
                },
            );
            push(row, &mut rows);
        }
    }

    // -- Módulo grande sintético (Unity single-thread) ----------------------
    if wanted("big_run") {
        let ctx = Rc::new(RefCell::new(context_with_module(
            &backend, &bytes_big, "{}",
        )));
        let n = scaled(100_000);
        let row = measure(
            MeasureCfg {
                name: "big_run_call_indirect",
                detail: format!(
                "run({n}): call_indirect rotativo entre {BIG_FUNCS} funções, heap 16 MiB não exposto"
            ),
                units_per_rep: n as f64,
                unit: "chamada",
                reps,
                warmup,
            },
            || {},
            {
                let ctx = Rc::clone(&ctx);
                move || {
                    eval_string(
                        &mut ctx.borrow_mut(),
                        &format!("String(globalThis.__ex.run({n}))"),
                    )
                }
            },
        );
        push(row, &mut rows);
    }
    if wanted("big_compile") {
        // Compile+instantiate frio: contexto novo por repetição (cache
        // de compilação é por contexto); decode base64 fora do tempo.
        let state: Rc<RefCell<Option<Context>>> = Rc::new(RefCell::new(None));
        let row = measure(
            MeasureCfg {
                name: "big_compile_instantiate",
                detail: format!(
                    "Module+Instance frios do módulo grande ({} B, {BIG_FUNCS} exports)",
                    bytes_big.len()
                ),
                units_per_rep: 1.0,
                unit: "modulo",
                reps,
                warmup,
            },
            {
                let state = Rc::clone(&state);
                let backend = backend.clone();
                let bytes_big = bytes_big.clone();
                move || {
                    let mut ctx = Context::default();
                    install(&mut ctx, &backend);
                    let setup = format!(
                        "{B64_JS}\nglobalThis.__bytes = __b64('{}'); 'ok'",
                        base64(&bytes_big)
                    );
                    assert_eq!(eval_string(&mut ctx, &setup), "ok");
                    *state.borrow_mut() = Some(ctx);
                }
            },
            {
                let state = Rc::clone(&state);
                move || {
                    let mut slot = state.borrow_mut();
                    let ctx = slot.as_mut().expect("contexto do before");
                    eval_string(
                        ctx,
                        "var m = new WebAssembly.Module(globalThis.__bytes); \
                         var inst = new WebAssembly.Instance(m, {}); \
                         String(inst.exports.f1999(1) + inst.exports.f0(1))",
                    )
                }
            },
        );
        push(row, &mut rows);
    }

    // -- Tabela Markdown (colar em docs/CRANELIFT-BENCH.md) -----------------
    println!("\n| carga | detalhe | mediana (ms) | min (ms) | max (ms) | ns/unidade | checksum |");
    println!("|---|---|---:|---:|---:|---:|---|");
    for row in &rows {
        let ns_per_unit = row.median_ms * 1e6 / row.units_per_rep;
        println!(
            "| {} | {} | {:.3} | {:.3} | {:.3} | {:.1} ns/{} | {} |",
            row.name,
            row.detail,
            row.median_ms,
            row.min_ms,
            row.max_ms,
            ns_per_unit,
            row.unit,
            row.result
        );
    }
}
