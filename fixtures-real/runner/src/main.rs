//! Runner de fixtures reais no motor mini-app (Boa + install_webassembly).
//! Uso: fixtures-real-runner <modo> <arquivo.wasm> [glue.js]
//! modos: emscripten | dart | kotlin | probe
use boa_engine::{Context, JsValue, Source};
use telegram_miniapp::wasm::install_webassembly;

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [u32::from(chunk[0]), u32::from(*chunk.get(1).unwrap_or(&0)), u32::from(*chunk.get(2).unwrap_or(&0))];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    out
}

const B64_JS: &str = "function __b64(s){var A='ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';var m={};for(var i=0;i<64;i++)m[A[i]]=i;var pad=s.endsWith('==')?2:(s.endsWith('=')?1:0);var out=new Uint8Array(s.length/4*3-pad);var o=0;for(var i=0;i<s.length;i+=4){var n=((m[s[i]]||0)<<18)|((m[s[i+1]]||0)<<12)|((m[s[i+2]]||0)<<6)|(m[s[i+3]]||0);if(o<out.length)out[o++]=(n>>16)&255;if(o<out.length)out[o++]=(n>>8)&255;if(o<out.length)out[o++]=n&255;}return out;}";

const PRELUDE: &str = r#"
globalThis.__log = [];
globalThis.console = { log: (...a)=>{ globalThis.__log.push('console: '+a.join(' ')); },
                       error: (...a)=>{ globalThis.__log.push('console.error: '+a.join(' ')); } };
function step(name, fn){ try { var r = fn(); globalThis.__log.push(name+': OK'+(r!==undefined?' = '+String(r):'')); return r; }
  catch(e){ globalThis.__log.push(name+': FAIL '+(e && e.constructor ? e.constructor.name : typeof e)+': '+(e && e.message !== undefined ? e.message : String(e))); return undefined; } }
"#;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).expect("modo").clone();
    let path = args.get(2).expect("wasm path").clone();
    let glue = args.get(3).map(|p| std::fs::read_to_string(p).expect("glue"));
    let bytes = std::fs::read(&path).expect("ler wasm");
    let mut ctx = Context::default();
    install_webassembly(&mut ctx).expect("install_webassembly");
    let supply = if mode == "emscripten-js" { "globalThis.__supplyJs = true;\n" } else { "" };
    let body = match mode.as_str() {
        "probe" => r#"
var mod = step('Module', ()=> new WebAssembly.Module(__bytes));
if (mod) {
  step('imports', ()=> WebAssembly.Module.imports(mod).length);
  step('exports', ()=> WebAssembly.Module.exports(mod).map(e=>e.name+':'+e.kind).join(','));
  step('validate', ()=> WebAssembly.validate(__bytes));
  step('Module+builtins-opt', ()=> new WebAssembly.Module(__bytes, {builtins:['js-string'], importedStringConstants:''}) ? 'compiled' : '?');
  step('Instance({})', ()=> new WebAssembly.Instance(mod, {}) ? 'instantiated' : '?');
}
"#.to_string(),
        "emscripten" | "emscripten-js" => r#"
var mod = step('Module', ()=> new WebAssembly.Module(__bytes));
var mem = step('Memory shared 256/256', ()=> new WebAssembly.Memory({initial:256, maximum:256, shared:true}));
var stdout = '';
var imports = { env: {
    memory: mem,
    // emscripten_get_now/check_blocking/exit/resize_heap e todos
    // os pthread env.* ausentes de proposito: host deve suprir.
  }, wasi_snapshot_preview1: {
    fd_write: (fd, iovs, iovsLen, nwrittenPtr)=>{
      var view = new DataView(mem.buffer); var total = 0;
      for (var i=0;i<iovsLen;i++){ var ptr=view.getUint32(iovs+i*8,true); var len=view.getUint32(iovs+i*8+4,true);
        var bytes=new Uint8Array(mem.buffer, ptr, len);
        for (var j=0;j<len;j++) stdout += String.fromCharCode(bytes[j]);
        total += len; }
      view.setUint32(nwrittenPtr, total, true); return 0; },
  }};
// imports pthread env.* ausentes de proposito: host deve suprir
if (globalThis.__supplyJs) {
  imports.env._emscripten_receive_on_main_thread_js = (a,b,c,d,e,f,g)=>0.0;
  imports.env._emscripten_notify_mailbox_postmessage = (a,b)=>{};
  imports.env._emscripten_init_main_thread_js = (a)=>{};
  delete imports.env._emscripten_thread_cleanup;
}
var inst = step('Instance(host-pthread)', ()=> new WebAssembly.Instance(mod, imports));
if (inst) {
  step('__wasm_call_ctors', ()=> inst.exports.__wasm_call_ctors());
  step('fib(20)', ()=> inst.exports.fib(20));
  step('run_pthread_fixture', ()=> inst.exports.run_pthread_fixture());
  globalThis.__log.push('stdout: '+JSON.stringify(stdout));
}
"#.to_string(),
        "dart" => r#"
var mod = step('Module(no-opt)', ()=> new WebAssembly.Module(__bytes));
var modB = step('Module(builtins js-string)', ()=> new WebAssembly.Module(__bytes, {builtins:['js-string'], importedStringConstants:''}));
var tag = step('JSTag/Tag', ()=> WebAssembly.JSTag || new WebAssembly.Tag({parameters:['externref']}));
var imports = {
  dart2wasm: {
    B: s => { globalThis.__log.push('dart print: '+s); },
    C: Function.prototype.call.bind(Number.prototype.toString),
    D: Function.prototype.call.bind(String.prototype.indexOf),
    E: (exn) => String(exn),
    F: () => '',
    G: s => JSON.stringify(s),
    H: Function.prototype.call.bind(Number.prototype.toString),
    I: Function.prototype.call.bind(BigInt.prototype.toString),
    J: (exn) => null,
    K: o => o === undefined,
    L: o => String(o),
    M: s => s.toUpperCase(),
    N: Object.is,
  },
  Math: Math, Date: Date, Object: Object, Array: Array, Reflect: Reflect,
  WebAssembly: { JSTag: tag },
  "": new Proxy({}, { get(_, prop) { return prop; } }),
  "wasm:js-string": {
    concat: (a,b)=> a+b,
    test: (s)=> typeof s === 'string' ? 1 : 0,
    length: (s)=> s.length,
  },
};
var inst = step('Instance(dart-glue-adapted)', ()=> new WebAssembly.Instance(modB || mod, imports));
if (inst) step('$invokeMain', ()=> inst.exports.$invokeMain([]));
"#.to_string(),
        "kotlin" => r#"
var mod = step('Module(no-opt)', ()=> new WebAssembly.Module(__bytes));
var modB = step('Module(builtins js-string)', ()=> new WebAssembly.Module(__bytes, {builtins:['js-string'], importedStringConstants:"'"}));
var inst = step('Instance(kotlin-glue-adapted)', ()=> new WebAssembly.Instance(modB || mod, globalThis.__kotlinImportObject));
if (inst) step('_start', ()=> inst.exports._start());
"#.to_string(),
        other => panic!("modo desconhecido {other}"),
    };
    let script = format!("{B64_JS}\n{PRELUDE}\nvar __bytes = __b64('{}');\n{}\n{}\nglobalThis.__log.join('\\n')",
        base64(&bytes), format!("{supply}{}", glue.unwrap_or_default()), body);
    match ctx.eval(Source::from_bytes(script.as_bytes())) {
        Ok(v) => {
            ctx.run_jobs();
            match &v {
                JsValue::String(s) => println!("{}", s.to_std_string_lossy()),
                other => println!("(resultado nao-string) {}", other.display()),
            }
        }
        Err(e) => println!("EVAL FAIL: {e}"),
    }
}
