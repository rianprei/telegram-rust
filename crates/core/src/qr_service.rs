//! Rede do login por QR: export/polling/import/migração/2FA sobre o
//! `State` do service. A lógica pura (builders, parsing, backoff,
//! matriz) mora em `crate::qr_login` e é testada sem rede.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use grammers_client::client::PasswordToken;
use grammers_client::tl;
use grammers_client::{Client, InvocationError};
use grammers_session::types::{PeerAuth, PeerInfo, UpdateState, UpdatesState};
use grammers_session::Session;

use super::{authorized, now_unix, Event, State};
use crate::qr_login::{self, QrAuthorizedUser, QrLoginStep, QrRpcError};

fn fail(state: &mut State, evt_tx: &Sender<Event>, message: String) {
    state.qr = None;
    state.qr_next_poll = None;
    let _ = evt_tx.send(Event::QrLoginFailed { message });
}

fn schedule(state: &mut State, delay: Duration) {
    state.qr_next_poll = Some(Instant::now() + delay);
}

/// Tick do service: poll vencido → um export.
pub(super) async fn qr_poll_due(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    if state.qr.is_none() || state.authorized {
        return;
    }
    let due = state.qr_next_poll.is_some_and(|at| Instant::now() >= at);
    if due {
        state.qr_next_poll = None;
        qr_export_once(state, client, evt_tx).await;
    }
}

/// Um `auth.exportLoginToken` + tratamento do passo/erro.
pub(super) async fn qr_export_once(state: &mut State, client: &Client, evt_tx: &Sender<Event>) {
    if state.qr.is_none() {
        return;
    }
    let request =
        qr_login::build_export_login_token(state.api_id, state.api_hash.clone(), Vec::new());
    match client.invoke(&request).await {
        Ok(result) => {
            let step = qr_login::step_from_tl(result);
            handle_step(state, client, step, None, evt_tx).await;
        }
        Err(e) => handle_error(state, client, e, None, evt_tx).await,
    }
}

/// Passo do fluxo. `migrated_dc` = DC onde o import acabou de rodar
/// (sucesso/2FA/token novo passam a morar nele).
async fn handle_step(
    state: &mut State,
    client: &Client,
    step: QrLoginStep,
    migrated_dc: Option<i32>,
    evt_tx: &Sender<Event>,
) {
    match step {
        QrLoginStep::Token { expires, token } => {
            if let Some(dc) = migrated_dc {
                set_home_dc(state, dc).await;
            }
            let Some(qr) = state.qr.as_mut() else { return };
            let changed = qr.on_token(token.clone(), expires);
            let delay = qr.next_poll_delay(now_unix());
            if changed {
                match qr_login::encode_qr(&qr_login::qr_login_url(&token)) {
                    Ok(matrix) => {
                        let _ = evt_tx.send(Event::QrLoginToken {
                            matrix,
                            expires_unix: i64::from(expires),
                        });
                    }
                    Err(e) => {
                        fail(state, evt_tx, e);
                        return;
                    }
                }
            }
            schedule(state, delay);
        }
        QrLoginStep::MigrateTo { dc_id, token } => {
            let allowed = state.qr.as_mut().is_some_and(|qr| qr.on_migration());
            if !allowed {
                fail(
                    state,
                    evt_tx,
                    "migrações de DC demais no login QR; tente de novo".into(),
                );
                return;
            }
            let request = qr_login::build_import_login_token(token);
            match client.invoke_in_dc(dc_id, &request).await {
                Ok(result) => {
                    let step = qr_login::step_from_tl(result);
                    Box::pin(handle_step(state, client, step, Some(dc_id), evt_tx)).await;
                }
                Err(e) => handle_error(state, client, e, Some(dc_id), evt_tx).await,
            }
        }
        QrLoginStep::Success(user) => {
            if let Some(dc) = migrated_dc {
                set_home_dc(state, dc).await;
            }
            qr_success(state, client, user, evt_tx).await;
        }
        QrLoginStep::SignUpRequired => {
            fail(
                state,
                evt_tx,
                "conta inexistente: crie primeiro no app oficial".into(),
            );
        }
    }
}

async fn handle_error(
    state: &mut State,
    client: &Client,
    error: InvocationError,
    migrated_dc: Option<i32>,
    evt_tx: &Sender<Event>,
) {
    let kind = match &error {
        InvocationError::Rpc(rpc) => {
            qr_login::classify_rpc_error(&rpc.name, rpc.value.map(i64::from))
        }
        _ => QrRpcError::Other,
    };
    match kind {
        QrRpcError::PasswordNeeded => {
            // Aceito no celular, mas a conta tem 2FA: a senha é
            // conferida no DC onde a conta mora.
            if let Some(dc) = migrated_dc {
                set_home_dc(state, dc).await;
            }
            state.qr = None;
            state.qr_next_poll = None;
            match client.invoke(&tl::functions::account::GetPassword {}).await {
                Ok(password) => {
                    let password: tl::types::account::Password = password.into();
                    let token = PasswordToken::new(password);
                    let hint = token.hint().map(str::to_string);
                    state.password_token = Some(token);
                    let _ = evt_tx.send(Event::NeedPassword { hint });
                }
                Err(e) => {
                    let _ = evt_tx.send(Event::QrLoginFailed {
                        message: format!("senha 2FA: {e}"),
                    });
                }
            }
        }
        QrRpcError::FloodWait(secs) => {
            schedule(state, Duration::from_secs(secs));
        }
        QrRpcError::TokenExpired => {
            // Exporta um token novo já, mas com teto p/ não girar
            // em loop se o servidor recusar sempre.
            let retry = state
                .qr
                .as_mut()
                .and_then(|qr| qr.on_transient_error().map(|_| ()));
            match retry {
                Some(()) => schedule(state, Duration::ZERO),
                None => fail(state, evt_tx, format!("login QR: {error}")),
            }
        }
        QrRpcError::Other => {
            let backoff = state.qr.as_mut().and_then(|qr| qr.on_transient_error());
            match backoff {
                Some(delay) => schedule(state, delay),
                None => fail(state, evt_tx, format!("login QR: {error}")),
            }
        }
    }
}

async fn set_home_dc(state: &State, dc_id: i32) {
    if let Some(session) = &state.session {
        let _ = session.set_home_dc_id(dc_id).await;
    }
}

/// Sucesso: cacheia o próprio peer + estado de updates na sessão
/// (o que o `complete_login` privado do grammers faz no login por
/// telefone) e emite `Authorized` — a UI reconecta p/ updates.
async fn qr_success(
    state: &mut State,
    client: &Client,
    user: QrAuthorizedUser,
    evt_tx: &Sender<Event>,
) {
    if let Some(session) = &state.session {
        let _ = session
            .cache_peer(PeerInfo::User {
                id: user.user_id,
                auth: user.access_hash.map(PeerAuth::from_hash),
                bot: Some(user.bot),
                is_self: Some(true),
            })
            .await;
        if let Ok(tl::enums::updates::State::State(s)) =
            client.invoke(&tl::functions::updates::GetState {}).await
        {
            let _ = session
                .set_update_state(UpdateState::All(UpdatesState {
                    pts: s.pts,
                    qts: s.qts,
                    date: s.date,
                    seq: s.seq,
                    channels: Vec::new(),
                }))
                .await;
        }
    }
    let name = if user.name.is_empty() {
        match client.get_me().await {
            Ok(me) => me.full_name(),
            Err(_) => String::new(),
        }
    } else {
        user.name
    };
    authorized(state, client, name, evt_tx).await;
}
