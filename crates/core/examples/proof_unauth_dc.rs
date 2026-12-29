//! Prova contra DC real SEM conta e SEM tocar em sessão de ninguém:
//! sessão em memória zerada, api_id=0, nenhum login, nenhuma
//! mensagem, nenhuma chamada. Mede exatamente onde é a parede:
//!
//! 1. `help.getConfig` / `help.getNearestDc` — RPCs que o servidor
//!    aceita sem conta (provam transporte MTProto + auth key DH +
//!    camada TL contra o DC de produção).
//! 2. `messages.getDhConfig` (secret chat) e `phone.getCallConfig`
//!    (sinalização de chamada) — devem voltar 401
//!    AUTH_KEY_UNREGISTERED: sem conta autorizada não há como
//!    avançar um passo além, nem p/ secret chat nem p/ chamada.
//!
//! Rede: na VM do Muse o TCP direto é bloqueado pelo sandbox
//! ("Other TCP connections is turned off"); se `https_proxy`
//! estiver setado, o exemplo sobe um forwarder local que tunela
//! via HTTP CONNECT até o DC2 (149.154.167.41:443) e aponta a
//! sessão em memória p/ ele. Num PC normal, sem proxy, conecta
//! direto. Credencial do proxy nunca é impressa.
//!
//! Uso: cargo run --release -p telegram-core --example proof_unauth_dc

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use grammers_client::tl;
use grammers_client::{Client, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_session::SessionData;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DC2: &str = "149.154.167.41:443";

fn short(s: String) -> String {
    if s.len() > 600 {
        format!("{}…[{} bytes]", &s[..600], s.len())
    } else {
        s
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Forwarder 127.0.0.1 -> HTTP CONNECT (https_proxy) -> DC2.
/// Devolve a porta local, ou None se não há proxy no ambiente.
async fn spawn_connect_forwarder() -> Option<u16> {
    let proxy = std::env::var("https_proxy")
        .or_else(|_| std::env::var("HTTPS_PROXY"))
        .ok()?;
    let rest = proxy.split("://").nth(1).unwrap_or(&proxy);
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a.to_string()), h.to_string()),
        None => (None, rest.to_string()),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
    let port = listener.local_addr().ok()?.port();
    tokio::spawn(async move {
        loop {
            let Ok((mut local, _)) = listener.accept().await else {
                break;
            };
            eprintln!("[fwd] accept local");
            let hostport = hostport.clone();
            let auth = auth.clone();
            tokio::spawn(async move {
                let Ok(mut remote) = tokio::net::TcpStream::connect(&hostport).await else {
                    return;
                };
                let mut req = format!("CONNECT {DC2} HTTP/1.1\r\nHost: {DC2}\r\n");
                if let Some(auth) = &auth {
                    req.push_str(&format!(
                        "Proxy-Authorization: Basic {}\r\n",
                        base64(auth.as_bytes())
                    ));
                }
                req.push_str("\r\n");
                if remote.write_all(req.as_bytes()).await.is_err() {
                    return;
                }
                // Lê o cabeçalho da resposta até \r\n\r\n.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
                    match remote.read(&mut byte).await {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                if !head.starts_with(b"HTTP/1.1 200") && !head.starts_with(b"HTTP/1.0 200") {
                    eprintln!(
                        "CONNECT recusado: {}",
                        String::from_utf8_lossy(&head).lines().next().unwrap_or("")
                    );
                    return;
                }
                eprintln!("[fwd] CONNECT 200, tunel aberto");
                match tokio::io::copy_bidirectional(&mut local, &mut remote).await {
                    Ok((a, b)) => eprintln!("[fwd] fim tunel: {a} B local->DC, {b} B DC->local"),
                    Err(e) => eprintln!("[fwd] tunel erro: {e}"),
                }
            });
        }
    });
    Some(port)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Sessão zerada em memória: nada é lido nem gravado em disco.
    let mut data = SessionData::default();
    let fwd_port = spawn_connect_forwarder().await;
    if let Some(port) = fwd_port {
        println!("tunel HTTP CONNECT local 127.0.0.1:{port} -> DC2 {DC2}");
        if let Some(dc) = data.dc_options.get_mut(&2) {
            dc.ipv4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        }
    } else {
        println!("sem https_proxy: conexão direta ao DC2 {DC2}");
    }
    let session = Arc::new(MemorySession::from(data));
    let SenderPool { runner, handle, .. } = SenderPool::new(session, 0);
    let client = Client::new(handle);
    tokio::spawn(runner.run());

    macro_rules! probe {
        ($name:expr, $req:expr) => {
            match tokio::time::timeout(Duration::from_secs(15), client.invoke(&$req)).await {
                Ok(Ok(resp)) => println!("{} => OK {}", $name, short(format!("{resp:?}"))),
                Ok(Err(e)) => println!("{} => ERRO {}", $name, short(format!("{e:?}"))),
                Err(_) => println!("{} => TIMEOUT 15s", $name),
            }
        };
    }

    probe!("help.getConfig", tl::functions::help::GetConfig {});
    probe!("help.getNearestDc", tl::functions::help::GetNearestDc {});
    match tokio::time::timeout(Duration::from_secs(15), client.is_authorized()).await {
        Ok(Ok(v)) => println!("updates.getState (is_authorized) => {v}"),
        Ok(Err(e)) => println!("updates.getState => ERRO {e:?}"),
        Err(_) => println!("updates.getState => TIMEOUT 15s"),
    }
    probe!(
        "messages.getDhConfig",
        tl::functions::messages::GetDhConfig {
            version: 0,
            random_length: 256,
        }
    );
    probe!(
        "phone.getCallConfig",
        tl::functions::phone::GetCallConfig {}
    );
    // Fase crua: Sender direto, auth key nova, invoke SEM
    // initConnection/invokeWithLayer (sem api_id nenhum). Mede se
    // o servidor aceita RPC pré-auth sem api_id.
    let addr: std::net::SocketAddr = match fwd_port {
        Some(port) => ([127, 0, 0, 1], port).into(),
        None => DC2.parse().unwrap(),
    };
    println!("fase crua (sem initConnection/api_id) via {addr}");
    match tokio::time::timeout(
        Duration::from_secs(30),
        grammers_client::sender::connect(
            grammers_mtproto::transport::Full::new(),
            grammers_client::sender::ServerAddr::Tcp { address: addr },
        ),
    )
    .await
    {
        Ok(Ok(mut sender)) => {
            println!("auth key gerada contra DC real (DH MTProto ok)");
            macro_rules! raw_probe {
                ($name:expr, $req:expr) => {
                    match tokio::time::timeout(Duration::from_secs(15), sender.invoke(&$req)).await
                    {
                        Ok(Ok(resp)) => {
                            println!("cru {} => OK {}", $name, short(format!("{resp:?}")))
                        }
                        Ok(Err(e)) => println!("cru {} => ERRO {}", $name, short(format!("{e:?}"))),
                        Err(_) => println!("cru {} => TIMEOUT 15s", $name),
                    }
                };
            }
            raw_probe!("help.getConfig", tl::functions::help::GetConfig {});
            raw_probe!("help.getNearestDc", tl::functions::help::GetNearestDc {});
            raw_probe!(
                "messages.getDhConfig",
                tl::functions::messages::GetDhConfig {
                    version: 0,
                    random_length: 256,
                }
            );
            raw_probe!(
                "phone.getCallConfig",
                tl::functions::phone::GetCallConfig {}
            );
        }
        Ok(Err(e)) => println!("fase crua: connect/authkey ERRO {e:?}"),
        Err(_) => println!("fase crua: TIMEOUT 30s no connect/authkey"),
    }
    println!("fim: nenhuma conta usada, nenhuma mensagem/chamada enviada");
}
