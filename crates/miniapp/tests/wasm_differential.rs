//! Teste diferencial JIT (tradutor próprio sobre cranelift 0.139.1)
//! vs wasmi: o mesmo workload JS roda em dois processos filhos, um
//! com `TG_WASM_JIT=0` (wasmi puro) e outro com `TG_WASM_JIT=1`, e
//! os resultados têm de ser idênticos (valores e classe dos traps).
//! Processo separado porque o backend é escolhido por env na
//! compilação do módulo e testes paralelos disputariam a env.

use boa_engine::{Context, Source};
use telegram_miniapp::wasm::install_webassembly;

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
    body.push(0x0b);
    let mut out = leb_u(body.len() as u64);
    out.extend(body);
    out
}

/// Módulo diferencial: fib recursivo, loop, memória+grow, float,
/// traps (div/unreachable/oob), multi-value, bulk, call_indirect,
/// global mutável e SIMD (v128.const/store).
/// Tipos: 0:()->i32 1:(i32)->i32 2:(i32,i32)->i32 3:(f64)->i32
///        4:()->(i32,i32)
fn diff_module() -> Vec<u8> {
    let types = section(
        1,
        &vec_of(&[
            func_type(&[], &[I32]),
            func_type(&[I32], &[I32]),
            func_type(&[I32, I32], &[I32]),
            func_type(&[F64], &[I32]),
            func_type(&[], &[I32, I32]),
        ]),
    );
    // (nome, tipo, corpo) — fib é a função 0 (recursão), target é 10.
    let f64_1_5 = 1.5f64.to_le_bytes();
    let mut float_code = vec![0x20, 0, 0x20, 0, 0xa2, 0x44];
    float_code.extend_from_slice(&f64_1_5);
    float_code.extend_from_slice(&[0xa0, 0x9f, 0xfc, 0x02]);
    let mut simd_code = vec![0x41, 0, 0xfd, 0x0c];
    simd_code.extend(1u8..=16);
    simd_code.extend_from_slice(&[
        0xfd, 0x0b, 0x00, 0x00, // v128.store align=0 offset=0
        0x41, 0, 0x2d, 0x00, 0x00, // i32.load8_u(0)
        0x41, 15, 0x2d, 0x00, 0x00, // i32.load8_u(15)
        0x6a,
    ]);
    let funcs: Vec<(&str, u8, Vec<u8>)> = vec![
        (
            "fib",
            1,
            func_body(
                &[],
                &[
                    0x20, 0, 0x41, 2, 0x48, 0x04, 0x7f, 0x20, 0, 0x05, 0x20, 0, 0x41, 1, 0x6b,
                    0x10, 0, 0x20, 0, 0x41, 2, 0x6b, 0x10, 0, 0x6a, 0x0b,
                ],
            ),
        ),
        (
            "sumsq",
            1,
            func_body(
                &[(2, I32)],
                &[
                    0x02, 0x40, 0x03, 0x40, 0x20, 1, 0x20, 0, 0x4e, 0x0d, 1, 0x20, 2, 0x20, 1,
                    0x20, 1, 0x6c, 0x6a, 0x21, 2, 0x20, 1, 0x41, 1, 0x6a, 0x21, 1, 0x0c, 0, 0x0b,
                    0x0b, 0x20, 2,
                ],
            ),
        ),
        (
            "memtest",
            0,
            func_body(
                &[],
                &[
                    0x41, 0, 0x41, 0xb9, 0xe0, 0x00, 0x36, 0x02, 0x00, // store(0, 12345)
                    0x41, 4, 0x41, 0xe7, 0x07, 0x36, 0x02, 0x00, // store(4, 999)
                    0x41, 0, 0x28, 0x02, 0x00, 0x41, 4, 0x28, 0x02, 0x00, 0x6a, // load+load
                    0x3f, 0x00, 0x6a, // + memory.size
                    0x41, 1, 0x40, 0x00, 0x6a, // + memory.grow(1)
                    0x3f, 0x00, 0x6a, // + memory.size
                ],
            ),
        ),
        ("floaty", 3, func_body(&[], &float_code)),
        ("div", 2, func_body(&[], &[0x20, 0, 0x20, 1, 0x6d])),
        ("boom", 0, func_body(&[], &[0x00])),
        (
            "oob",
            0,
            func_body(&[], &[0x41, 0xf0, 0xa2, 0x04, 0x28, 0x02, 0x00]),
        ),
        ("pair", 4, func_body(&[], &[0x41, 7, 0x41, 9])),
        (
            "bulkfill",
            0,
            func_body(
                &[],
                &[
                    0x41, 0, 0x41, 0xc1, 0x00, 0x41, 0xe4, 0x00, 0xfc, 0x0b, 0x00, 0x41, 50, 0x2d,
                    0x00, 0x00,
                ],
            ),
        ),
        (
            "bulkcopy",
            0,
            func_body(
                &[],
                &[
                    0x41, 0xc8, 0x01, 0x41, 0, 0x41, 0xe4, 0x00, 0xfc, 0x0a, 0x00, 0x00, 0x41,
                    0xfa, 0x01, 0x2d, 0x00, 0x00,
                ],
            ),
        ),
        (
            "inc",
            0,
            func_body(&[], &[0x23, 0, 0x41, 1, 0x6a, 0x24, 0, 0x23, 0]),
        ),
        ("target", 1, func_body(&[], &[0x20, 0, 0x41, 3, 0x6c])),
        (
            "caller",
            2,
            func_body(&[], &[0x20, 0, 0x20, 1, 0x11, 0x01, 0x00]),
        ),
        ("simd", 0, func_body(&[], &simd_code)),
    ];
    let func_decls = section(
        3,
        &vec_of(&funcs.iter().map(|(_, ty, _)| vec![*ty]).collect::<Vec<_>>()),
    );
    let tables = section(4, &vec_of(&[vec![FUNCREF, 0x01, 2, 4]]));
    let memories = section(5, &vec_of(&[vec![0x00, 1]]));
    let globals = section(6, &vec_of(&[vec![I32, 0x01, 0x41, 10, 0x0b]]));
    let mut exports: Vec<Vec<u8>> = funcs
        .iter()
        .enumerate()
        .map(|(i, (n, _, _))| {
            let mut e = name(n);
            e.push(0);
            e.extend(leb_u(i as u64));
            e
        })
        .collect();
    let mut mem_export = name("memory");
    mem_export.extend_from_slice(&[2, 0]);
    exports.push(mem_export);
    let exports = section(7, &vec_of(&exports));
    // elem: tabela[0] = target (função 10)
    let elems = section(9, &vec_of(&[vec![0x00, 0x41, 0x00, 0x0b, 0x01, 11]]));
    let code = section(
        10,
        &vec_of(&funcs.iter().map(|(_, _, b)| b.clone()).collect::<Vec<_>>()),
    );
    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    for s in [
        types, func_decls, tables, memories, globals, exports, elems, code,
    ] {
        out.extend_from_slice(&s);
    }
    out
}

fn workload() -> String {
    let bytes: Vec<String> = diff_module().iter().map(|b| b.to_string()).collect();
    let script = format!(
        r#"
        const bytes = new Uint8Array([{}]);
        const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), {{}});
        const e = inst.exports;
        const out = [];
        const t = (f) => {{ try {{ out.push(f()); }} catch (err) {{ out.push(err.name); }} }};
        t(() => e.fib(20));
        t(() => e.sumsq(1000));
        t(() => e.oob());
        t(() => e.memtest());
        t(() => e.floaty(3.0));
        t(() => e.div(7, 2));
        t(() => e.div(1, 0));
        t(() => e.boom());
        t(() => e.pair().join(","));
        t(() => e.bulkfill()); t(() => e.bulkcopy());
        t(() => e.inc());
        t(() => e.inc());
        t(() => e.caller(14, 0));
        t(() => e.caller(14, 1));
        t(() => e.simd());
        t(() => e.fib(25));
        JSON.stringify(out)
        "#,
        bytes.join(",")
    );
    let mut ctx = Context::default();
    install_webassembly(&mut ctx).expect("install");
    let value = ctx
        .eval(Source::from_bytes(script.as_bytes()))
        .expect("workload eval");
    value
        .as_string()
        .expect("workload devolve string")
        .to_std_string_escaped()
}

#[test]
fn diferencial_jit_vs_wasmi() {
    if std::env::var_os("TG_DIFF_CHILD").is_some() {
        println!("RESULT:{}", workload());
        return;
    }
    let exe = std::env::current_exe().expect("current_exe");
    let run = |jit: &str| -> String {
        let cache =
            std::env::temp_dir().join(format!("tg-diff-cache-{jit}-{}", std::process::id()));
        let output = std::process::Command::new(&exe)
            .args(["diferencial_jit_vs_wasmi", "--exact", "--nocapture"])
            .env("TG_DIFF_CHILD", "1")
            .env("TG_WASM_JIT", jit)
            .env("TG_WASM_JIT_CACHE_DIR", &cache)
            .output()
            .expect("spawn filho");
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("RESULT:"))
            .unwrap_or_else(|| panic!("filho jit={jit} sem RESULT: {stdout}"))
            .to_string()
    };
    let wasmi = run("0");
    let jit = run("1");
    assert_eq!(wasmi, jit, "JIT novo diverge do wasmi");
    // Valores conhecidos (não só igualdade entre backends).
    assert!(jit.contains("6765"), "fib(20)=6765 esperado em {jit}");
    assert!(jit.contains("13348"), "memtest=13348 esperado em {jit}");
}
