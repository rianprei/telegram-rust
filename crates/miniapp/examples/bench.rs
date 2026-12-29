//! Bench reproduzível (sem criterion): `cargo run --release -p telegram-miniapp --example bench`
use std::time::Instant;
use telegram_miniapp::{MiniApp, ThemeParams, WebAppInit};

fn init() -> WebAppInit {
    WebAppInit {
        init_data: "query_id=bench&hash=bench".into(),
        init_data_unsafe: serde_json::json!({"user":{"id":1,"first_name":"Bench"}}),
        platform: "tdesktop".into(),
        version: "7.10".into(),
        color_scheme: "dark".into(),
        theme_params: ThemeParams::default(),
        viewport_height: 700.0,
        viewport_stable_height: 700.0,
        is_expanded: false,
    }
}

fn bench(name: &str, iters: u32, mut f: impl FnMut()) {
    f(); // warmup
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        best = best.min(t.elapsed().as_secs_f64() * 1000.0 / iters as f64);
    }
    println!("{name}: {best:.3} ms/op");
}

fn main() {
    let demo = include_str!("../assets/demo-miniapp.html");
    bench("miniapp load demo", 20, || {
        let app = MiniApp::load(demo, &init(), 420.0, |_| None).expect("load");
        std::hint::black_box(app.layout().content_height);
    });
    let mut app = MiniApp::load(demo, &init(), 420.0, |_| None).expect("load");
    let mut now = 0u64;
    bench("miniapp tick+sync demo", 200, || {
        now += 16;
        std::hint::black_box(app.tick(now).len());
        std::hint::black_box(app.sync().len());
    });
    // DOM grande: 2000 nós com CSS
    let mut big = String::from("<html><head><style>.c{display:flex;padding:4px}.t{color:#fff;font-size:14px}</style></head><body>");
    for i in 0..100 {
        big.push_str(&format!(
            "<div class='c'><span class='t'>item {i}</span><button>ok</button></div>"
        ));
    }
    big.push_str("</body></html>");
    bench("miniapp load DOM 300 nos", 3, || {
        let app = MiniApp::load(&big, &init(), 420.0, |_| None).expect("load");
        std::hint::black_box(app.layout().content_height);
    });
    // JS compute + DOM mutation
    let js = "<html><body><div id=x></div><script>let s=0;for(let i=0;i<200000;i++){s+=Math.sqrt(i)}document.getElementById('x').textContent=String(s);</script></body></html>";
    bench("miniapp load JS 200k sqrt", 5, || {
        let app = MiniApp::load(js, &init(), 420.0, |_| None).expect("load");
        std::hint::black_box(app.title().len());
    });
}
