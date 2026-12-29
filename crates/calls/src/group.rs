//! Group call de áudio: envelope JSON, participantes e estado.
//!
//! O `phone.joinGroupCall` recebe em `params` (DataJSON) um payload que
//! substitui o SDP: `ssrc`, `ufrag`, `pwd`, `fingerprints` (DTLS) e,
//! com vídeo, `ssrc-groups`. A resposta chega em
//! `updateGroupCallConnection` com `transport` (ufrag/pwd/fingerprints/
//! candidates do SFU) e seções `audio`/`video` (payload-types,
//! rtp-hdrexts). ICE/DTLS/SRTP em si são de outra frente; aqui só o
//! envelope, o modelo e a máquina de estados/rejoin.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::signaling::PeerRef;
use crate::{invalid, CallError, Result};

/// Fingerprint DTLS (`hash` ex. "sha-256", `setup` active/passive/actpass).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub hash: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub setup: String,
}

impl Fingerprint {
    pub fn new_sha256(fingerprint: impl Into<String>, setup: impl Into<String>) -> Self {
        Self {
            hash: "sha-256".to_string(),
            fingerprint: fingerprint.into(),
            setup: setup.into(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.hash.is_empty() || self.fingerprint.is_empty() {
            return Err(invalid("fingerprints", "hash/fingerprint vazios"));
        }
        // Formato "AA:BB:..." hexadecimal.
        let ok = self
            .fingerprint
            .split(':')
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
        if !ok {
            return Err(invalid(
                "fingerprints",
                "fingerprint fora do formato AA:BB:...",
            ));
        }
        Ok(())
    }
}

/// Feedback RTCP de um payload type (`rtcp-fbs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtcpFb {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtype: String,
}

/// Payload type RTP (ex.: opus 111/48000/2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadType {
    pub id: u8,
    pub name: String,
    pub clockrate: u32,
    #[serde(default)]
    pub channels: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    #[serde(rename = "rtcp-fbs", default, skip_serializing_if = "Vec::is_empty")]
    pub rtcp_fbs: Vec<RtcpFb>,
}

impl PayloadType {
    /// Opus padrão do Telegram (PT 111; o SFU pode pinar outro PT na
    /// resposta — quem manda é o `audio.payload-types` do servidor).
    pub fn opus() -> Self {
        let mut parameters = BTreeMap::new();
        parameters.insert("minptime".to_string(), "10".to_string());
        parameters.insert("useinbandfec".to_string(), "1".to_string());
        Self {
            id: 111,
            name: "opus".to_string(),
            clockrate: 48_000,
            channels: 2,
            parameters,
            rtcp_fbs: Vec::new(),
        }
    }

    pub fn is_opus(&self) -> bool {
        self.name.eq_ignore_ascii_case("opus")
    }

    /// VP8 padrão (PT 96; SFU pina o dele na resposta).
    pub fn vp8() -> Self {
        Self::video(96, "VP8")
    }

    /// VP9 padrão (PT 98).
    pub fn vp9() -> Self {
        Self::video(98, "VP9")
    }

    fn video(id: u8, name: &str) -> Self {
        let fb = |kind: &str, subtype: &str| RtcpFb {
            kind: kind.to_string(),
            subtype: subtype.to_string(),
        };
        Self {
            id,
            name: name.to_string(),
            clockrate: 90_000,
            channels: 0,
            parameters: BTreeMap::new(),
            rtcp_fbs: vec![
                fb("goog-remb", ""),
                fb("transport-cc", ""),
                fb("ccm", "fir"),
                fb("nack", ""),
                fb("nack", "pli"),
            ],
        }
    }

    /// RTX que repara o PT `apt`.
    pub fn rtx(id: u8, apt: u8) -> Self {
        let mut parameters = BTreeMap::new();
        parameters.insert("apt".to_string(), apt.to_string());
        Self {
            id,
            name: "rtx".to_string(),
            clockrate: 90_000,
            channels: 0,
            parameters,
            rtcp_fbs: Vec::new(),
        }
    }

    pub fn is_rtx(&self) -> bool {
        self.name.eq_ignore_ascii_case("rtx")
    }

    /// PT primário reparado por este RTX (`parameters.apt`).
    pub fn apt(&self) -> Option<u8> {
        self.parameters.get("apt").and_then(|v| v.parse().ok())
    }
}

/// Extensão de header RTP (`rtp-hdrexts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtpHdrExt {
    pub id: u8,
    pub uri: String,
}

/// Grupo de SSRCs (`ssrc-groups`, ex. FID vídeo+RTX).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SsrcGroup {
    pub semantics: String,
    pub sources: Vec<u32>,
}

/// Envelope de join que NÓS enviamos no `phone.joinGroupCall`.
///
/// O mínimo que o servidor aceita p/ áudio é ssrc+ufrag+pwd+fingerprints
/// (é o que os motores de group call geram sem vídeo). `payload-types`/
/// `rtp-hdrexts` são opcionais e só saem se preenchidos — o PT de opus
/// que vale é o pinado pelo SFU na resposta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinPayload {
    pub ssrc: u32,
    pub ufrag: String,
    pub pwd: String,
    pub fingerprints: Vec<Fingerprint>,
    #[serde(rename = "ssrc-groups", default, skip_serializing_if = "Vec::is_empty")]
    pub ssrc_groups: Vec<SsrcGroup>,
    #[serde(
        rename = "payload-types",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub payload_types: Vec<PayloadType>,
    #[serde(rename = "rtp-hdrexts", default, skip_serializing_if = "Vec::is_empty")]
    pub rtp_hdrexts: Vec<RtpHdrExt>,
}

impl JoinPayload {
    /// Join de áudio (sem vídeo): SSRC pinado + ICE + DTLS client.
    pub fn audio(
        ssrc: u32,
        ufrag: impl Into<String>,
        pwd: impl Into<String>,
        fingerprint: Fingerprint,
    ) -> Self {
        Self {
            ssrc,
            ufrag: ufrag.into(),
            pwd: pwd.into(),
            fingerprints: vec![fingerprint],
            ssrc_groups: Vec::new(),
            payload_types: Vec::new(),
            rtp_hdrexts: Vec::new(),
        }
    }

    /// Acrescenta opus + nível de áudio (opt-in; ver nota do struct).
    pub fn with_opus(mut self) -> Self {
        self.payload_types = vec![PayloadType::opus()];
        self.rtp_hdrexts = vec![RtpHdrExt {
            id: 1,
            uri: "urn:ietf:params:rtp-hdrext:ssrc-audio-level".to_string(),
        }];
        self
    }

    /// Acrescenta o anúncio de vídeo: grupos SIM (camadas simulcast,
    /// se >1) + FID (primário+RTX por camada) a partir de
    /// `video_ssrc_base` (camada i: primário base+2i, RTX base+2i+1),
    /// payload-types opus/VP8/rtx/VP9/rtx e extensões do tgcalls
    /// (1=audio-level, 2=abs-send-time, 3=transport-cc,
    /// 13=video-orientation). Devolve (payload, [(primário, rtx)]).
    /// Anunciar já no join permite ligar a câmera depois sem rejoin;
    /// o `video_stopped` do joinGroupCall deve ir `false`.
    pub fn with_video(mut self, video_ssrc_base: u32, layers: usize) -> (Self, Vec<(u32, u32)>) {
        let layers = layers.clamp(1, 3);
        let mut pairs = Vec::new();
        for i in 0..layers {
            let primary = video_ssrc_base.wrapping_add((i as u32) * 2);
            pairs.push((primary, primary.wrapping_add(1)));
        }
        if layers > 1 {
            self.ssrc_groups.push(SsrcGroup {
                semantics: "SIM".to_string(),
                sources: pairs.iter().map(|(p, _)| *p).collect(),
            });
        }
        for (primary, rtx) in &pairs {
            self.ssrc_groups.push(SsrcGroup {
                semantics: "FID".to_string(),
                sources: vec![*primary, *rtx],
            });
        }
        self.payload_types = vec![
            PayloadType::opus(),
            PayloadType::vp8(),
            PayloadType::rtx(97, 96),
            PayloadType::vp9(),
            PayloadType::rtx(99, 98),
        ];
        let ext = |id: u8, uri: &str| RtpHdrExt {
            id,
            uri: uri.to_string(),
        };
        self.rtp_hdrexts = vec![
            ext(1, "urn:ietf:params:rtp-hdrext:ssrc-audio-level"),
            ext(
                2,
                "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
            ),
            ext(
                3,
                "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
            ),
            ext(13, "urn:3gpp:video-orientation"),
        ];
        (self, pairs)
    }

    pub fn validate(&self) -> Result<()> {
        if self.ssrc == 0 {
            return Err(invalid("ssrc", "ssrc não pode ser 0"));
        }
        if self.ufrag.is_empty() || self.ufrag.len() > 256 {
            return Err(invalid("ufrag", "ufrag vazio ou longo demais"));
        }
        if self.pwd.is_empty() || self.pwd.len() > 256 {
            return Err(invalid("pwd", "pwd vazio ou longo demais"));
        }
        if self.fingerprints.is_empty() {
            return Err(invalid("fingerprints", "ao menos um fingerprint DTLS"));
        }
        for fp in &self.fingerprints {
            fp.validate()?;
        }
        for g in &self.ssrc_groups {
            if g.sources.is_empty() || g.sources.contains(&0) {
                return Err(invalid("ssrc-groups", "grupo vazio ou com fonte 0"));
            }
        }
        Ok(())
    }

    /// JSON pronto p/ o `params` (DataJSON) do joinGroupCall.
    pub fn to_json(&self) -> Result<String> {
        self.validate()?;
        serde_json::to_string(self).map_err(|e| CallError::Json(e.to_string()))
    }

    pub fn parse(json: &str) -> Result<Self> {
        let v: Self = serde_json::from_str(json).map_err(|e| CallError::Json(e.to_string()))?;
        v.validate()?;
        Ok(v)
    }
}

/// Candidate ICE do SFU. O servidor serializa números como strings
/// ("port":"1234"); mantemos string e oferecemos parse tipado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub port: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub foundation: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub network: String,
    /// Campos futuros do servidor, preservados.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Candidate {
    pub fn port_u16(&self) -> Result<u16> {
        self.port.parse().map_err(|_| {
            invalid(
                "candidates.port",
                format!("porta inválida: {:?}", self.port),
            )
        })
    }

    pub fn priority_u64(&self) -> Option<u64> {
        self.priority.parse().ok()
    }

    pub fn is_udp(&self) -> bool {
        self.protocol.eq_ignore_ascii_case("udp")
    }
}

/// Transporte do SFU na resposta do join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transport {
    pub ufrag: String,
    pub pwd: String,
    pub fingerprints: Vec<Fingerprint>,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
}

/// Seção de mídia da resposta (`audio`/`video`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MediaSection {
    #[serde(
        rename = "payload-types",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub payload_types: Vec<PayloadType>,
    #[serde(rename = "rtp-hdrexts", default, skip_serializing_if = "Vec::is_empty")]
    pub rtp_hdrexts: Vec<RtpHdrExt>,
    /// SSRCs do servidor nesta seção, quando presentes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssrcs: Vec<u32>,
    #[serde(
        rename = "server_sources",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub server_sources: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl MediaSection {
    /// PT de opus pinado pelo SFU (o que a mídia deve usar).
    pub fn opus_payload_type(&self) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| p.is_opus())
            .map(|p| p.id)
    }

    fn pt_named(&self, name: &str) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.id)
    }

    pub fn vp8_payload_type(&self) -> Option<u8> {
        self.pt_named("VP8")
    }

    pub fn vp9_payload_type(&self) -> Option<u8> {
        self.pt_named("VP9")
    }

    /// PT RTX que repara `apt`, se anunciado.
    pub fn rtx_payload_type(&self, apt: u8) -> Option<u8> {
        self.payload_types
            .iter()
            .find(|p| p.is_rtx() && p.apt() == Some(apt))
            .map(|p| p.id)
    }

    pub fn ext_id(&self, uri: &str) -> Option<u8> {
        self.rtp_hdrexts.iter().find(|e| e.uri == uri).map(|e| e.id)
    }
}

impl ParticipantVideo {
    /// SSRCs primários de vídeo (um por camada SIM; sem SIM, os
    /// primeiros de cada FID; sem grupos, `ssrcs` crus).
    pub fn primary_ssrcs(&self) -> Vec<u32> {
        if let Some(sim) = self
            .ssrc_groups
            .iter()
            .find(|g| g.semantics.eq_ignore_ascii_case("SIM"))
        {
            return sim.sources.clone();
        }
        let fids: Vec<u32> = self
            .ssrc_groups
            .iter()
            .filter(|g| g.semantics.eq_ignore_ascii_case("FID"))
            .filter_map(|g| g.sources.first().copied())
            .collect();
        if !fids.is_empty() {
            return fids;
        }
        self.ssrcs.clone()
    }

    /// SSRC RTX pareado com `primary` (grupo FID), se houver.
    pub fn rtx_ssrc_for(&self, primary: u32) -> Option<u32> {
        self.ssrc_groups
            .iter()
            .filter(|g| g.semantics.eq_ignore_ascii_case("FID"))
            .find(|g| g.sources.first() == Some(&primary))
            .and_then(|g| g.sources.get(1).copied())
    }
}

/// Resposta do servidor ao join (`updateGroupCallConnection.params`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteParams {
    pub transport: Transport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<MediaSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<MediaSection>,
}

impl RemoteParams {
    /// Parse tolerante: chaves desconhecidas ignoradas; RTMP/stream e
    /// conference sem transport viram `UnsupportedMode`.
    pub fn parse(json: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| CallError::Json(e.to_string()))?;
        let obj = value
            .as_object()
            .ok_or_else(|| CallError::Json("resposta não é objeto JSON".to_string()))?;
        if obj.get("stream").and_then(Value::as_bool) == Some(true) || obj.contains_key("rtmp") {
            return Err(CallError::UnsupportedMode(
                "group call em modo RTMP/stream".to_string(),
            ));
        }
        if !obj.contains_key("transport") {
            return Err(CallError::UnsupportedMode(
                "resposta sem transport (conference E2E?)".to_string(),
            ));
        }
        let parsed: Self =
            serde_json::from_value(value).map_err(|e| CallError::Json(e.to_string()))?;
        if parsed.transport.ufrag.is_empty() || parsed.transport.pwd.is_empty() {
            return Err(invalid("transport", "ufrag/pwd do SFU vazios"));
        }
        if parsed.transport.fingerprints.is_empty() {
            return Err(invalid("transport.fingerprints", "SFU sem fingerprint"));
        }
        for fp in &parsed.transport.fingerprints {
            fp.validate()?;
        }
        Ok(parsed)
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| CallError::Json(e.to_string()))
    }
}

/// Vídeo/apresentação de um participante (endpoint + fontes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ParticipantVideo {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssrcs: Vec<u32>,
    #[serde(rename = "ssrc-groups", default, skip_serializing_if = "Vec::is_empty")]
    pub ssrc_groups: Vec<SsrcGroup>,
}

/// Participante da group call (modelo do `groupCallParticipant`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Participant {
    pub peer: PeerRef,
    /// SSRC de áudio (`source`); `None`/0 = ainda sem mídia.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<u32>,
    #[serde(default)]
    pub date: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_date: Option<i32>,
    /// Volume 1..=20000 (10000 = 100%), quando presente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<i32>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub can_self_unmute: bool,
    #[serde(default)]
    pub just_joined: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<ParticipantVideo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<ParticipantVideo>,
}

/// Estado da group call local.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupState {
    Idle,
    Joining {
        ssrc: u32,
        attempt: u32,
    },
    Joined {
        ssrc: u32,
        remote: Box<RemoteParams>,
    },
    /// Caiu/perdeu a fonte: rejoin com SSRC novo após backoff.
    Rejoining {
        attempt: u32,
    },
    Leaving {
        ssrc: u32,
    },
    Left,
    Failed {
        reason: String,
    },
}

impl GroupState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Joining { .. } => "joining",
            Self::Joined { .. } => "joined",
            Self::Rejoining { .. } => "rejoining",
            Self::Leaving { .. } => "leaving",
            Self::Left => "left",
            Self::Failed { .. } => "failed",
        }
    }
}

/// Máquina de estados + participantes de uma group call.
///
/// Não faz I/O: devolve o SSRC/params p/ o core montar o pedido e
/// consome os eventos traduzidos.
#[derive(Debug, Clone)]
pub struct GroupCall {
    state: GroupState,
    participants: BTreeMap<String, Participant>,
    max_rejoin_attempts: u32,
}

impl Default for GroupCall {
    fn default() -> Self {
        Self::new()
    }
}

impl GroupCall {
    pub fn new() -> Self {
        Self {
            state: GroupState::Idle,
            participants: BTreeMap::new(),
            max_rejoin_attempts: 5,
        }
    }

    pub fn state(&self) -> &GroupState {
        &self.state
    }

    pub fn participants(&self) -> impl Iterator<Item = &Participant> {
        self.participants.values()
    }

    pub fn participant_count(&self) -> usize {
        self.participants.len()
    }

    /// Quem é o dono deste SSRC de áudio (pinagem SSRC → participante).
    pub fn peer_by_source(&self, source: u32) -> Option<&PeerRef> {
        self.participants
            .values()
            .find(|p| p.source == Some(source))
            .map(|p| &p.peer)
    }

    /// Começa (ou recomeça) o join com o SSRC dado. Devolve o attempt.
    pub fn begin_join(&mut self, ssrc: u32) -> Result<u32> {
        if ssrc == 0 {
            return Err(invalid("ssrc", "ssrc não pode ser 0"));
        }
        let attempt = match &self.state {
            GroupState::Idle | GroupState::Left | GroupState::Failed { .. } => 1,
            GroupState::Rejoining { attempt } => *attempt,
            other => {
                return Err(CallError::InvalidTransition {
                    state: other.name().to_string(),
                    event: "begin_join",
                })
            }
        };
        self.state = GroupState::Joining { ssrc, attempt };
        Ok(attempt)
    }

    /// `updateGroupCallConnection` chegou: estamos dentro.
    pub fn on_connection(&mut self, params_json: &str) -> Result<()> {
        let ssrc = match &self.state {
            GroupState::Joining { ssrc, .. } => *ssrc,
            other => {
                return Err(CallError::InvalidTransition {
                    state: other.name().to_string(),
                    event: "on_connection",
                })
            }
        };
        let remote = RemoteParams::parse(params_json)?;
        self.state = GroupState::Joined {
            ssrc,
            remote: Box::new(remote),
        };
        Ok(())
    }

    /// Join falhou. `ssrc_duplicate` = GROUPCALL_SSRC_DUPLICATE_MUCH:
    /// retry com SSRC novo (conta como rejoin).
    pub fn on_join_failed(&mut self, reason: impl Into<String>, ssrc_duplicate: bool) {
        let attempt = match &self.state {
            GroupState::Joining { attempt, .. } => *attempt,
            _ => 1,
        };
        if ssrc_duplicate && attempt < self.max_rejoin_attempts {
            self.state = GroupState::Rejoining {
                attempt: attempt + 1,
            };
        } else {
            self.state = GroupState::Failed {
                reason: reason.into(),
            };
        }
    }

    /// Transporte caiu ou `checkGroupCall` não reconhece mais nossa
    /// fonte: agenda rejoin (SSRC novo) ou falha ao estourar o teto.
    /// Devolve o backoff em segundos, se for rejoinar.
    pub fn on_connection_lost(&mut self) -> Option<u64> {
        let attempt = match &self.state {
            GroupState::Joined { .. } => 1,
            GroupState::Joining { attempt, .. } => *attempt,
            _ => return None,
        };
        if attempt >= self.max_rejoin_attempts {
            self.state = GroupState::Failed {
                reason: "rejoin esgotado".to_string(),
            };
            return None;
        }
        let next = attempt + 1;
        self.state = GroupState::Rejoining { attempt: next };
        Some(Self::backoff_secs(next))
    }

    /// Backoff do rejoin: 1, 2, 4, 8... teto 30s.
    pub fn backoff_secs(attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(5);
        (1u64 << shift).min(30)
    }

    /// Resultado do `checkGroupCall`: nossa fonte segue reconhecida?
    pub fn on_check_sources(&mut self, recognized: &[u32]) -> Option<u64> {
        if let GroupState::Joined { ssrc, .. } = &self.state {
            if !recognized.contains(ssrc) {
                return self.on_connection_lost();
            }
        }
        None
    }

    /// Upsert de participantes (update ou página). `left` remove.
    pub fn upsert_participants(&mut self, list: Vec<Participant>) {
        for p in list {
            self.participants.insert(p.peer.key(), p);
        }
    }

    pub fn remove_participant(&mut self, peer: &PeerRef) -> Option<Participant> {
        self.participants.remove(&peer.key())
    }

    /// Pede p/ sair; devolve a fonte p/ o `leaveGroupCall`.
    pub fn begin_leave(&mut self) -> Result<u32> {
        let ssrc = match &self.state {
            GroupState::Joined { ssrc, .. } | GroupState::Joining { ssrc, .. } => *ssrc,
            other => {
                return Err(CallError::InvalidTransition {
                    state: other.name().to_string(),
                    event: "begin_leave",
                })
            }
        };
        self.state = GroupState::Leaving { ssrc };
        Ok(ssrc)
    }

    pub fn on_left(&mut self) {
        self.state = GroupState::Left;
        self.participants.clear();
    }

    pub fn on_discarded(&mut self) {
        self.state = GroupState::Left;
        self.participants.clear();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const FP: &str = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:\
                      AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";

    fn join() -> JoinPayload {
        JoinPayload::audio(
            123_456_789,
            "abcd",
            "efghijklmnopqrstuvwx",
            Fingerprint::new_sha256(FP, "active"),
        )
    }

    #[test]
    fn envelope_join_roundtrip_e_forma() {
        let json = join().to_json().unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["ssrc"], 123_456_789);
        assert_eq!(v["ufrag"], "abcd");
        assert_eq!(v["fingerprints"][0]["hash"], "sha-256");
        assert_eq!(v["fingerprints"][0]["setup"], "active");
        // Mínimo de áudio: sem payload-types/ssrc-groups vazios no fio.
        assert!(v.get("payload-types").is_none());
        assert!(v.get("ssrc-groups").is_none());
        assert_eq!(JoinPayload::parse(&json).unwrap(), join());

        let with_opus = join().with_opus();
        let v: Value = serde_json::from_str(&with_opus.to_json().unwrap()).unwrap();
        assert_eq!(v["payload-types"][0]["name"], "opus");
        assert_eq!(v["payload-types"][0]["id"], 111);
        assert_eq!(
            JoinPayload::parse(&with_opus.to_json().unwrap()).unwrap(),
            with_opus
        );
    }

    #[test]
    fn envelope_invalido_rejeitado() {
        assert!(
            JoinPayload::audio(0, "u", "p", Fingerprint::new_sha256(FP, "active"))
                .validate()
                .is_err()
        );
        assert!(
            JoinPayload::audio(1, "", "p", Fingerprint::new_sha256(FP, "active"))
                .validate()
                .is_err()
        );
        assert!(
            JoinPayload::audio(1, "u", "p", Fingerprint::new_sha256("zz", "active"))
                .validate()
                .is_err()
        );
    }

    // Exemplo na forma documentada da resposta do SFU (números como
    // strings nos candidates, audio com PT pinado).
    const REMOTE: &str = r#"{
      "transport": {
        "ufrag": "srvUfrag", "pwd": "srvPwd0123456789abcd",
        "fingerprints": [{"hash":"sha-256","setup":"passive",
          "fingerprint":"11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00"}],
        "candidates": [{"generation":"0","component":"1","protocol":"udp",
          "port":"14001","ip":"91.108.56.1","foundation":"1","id":"c1",
          "priority":"2130706431","type":"host","network":"1"}]
      },
      "audio": {"payload-types":[{"id":111,"name":"opus","clockrate":48000,
        "channels":2,"parameters":{"minptime":"10","useinbandfec":"1"}}],
        "rtp-hdrexts":[{"id":1,"uri":"urn:ietf:params:rtp-hdrext:ssrc-audio-level"}]}
    }"#;

    #[test]
    fn parse_resposta_servidor() {
        let remote = RemoteParams::parse(REMOTE).unwrap();
        assert_eq!(remote.transport.ufrag, "srvUfrag");
        let cand = &remote.transport.candidates[0];
        assert_eq!(cand.port_u16().unwrap(), 14001);
        assert!(cand.is_udp());
        assert_eq!(cand.priority_u64(), Some(2_130_706_431));
        assert_eq!(
            remote.audio.as_ref().unwrap().opus_payload_type(),
            Some(111)
        );
        // Roundtrip estável.
        assert_eq!(
            RemoteParams::parse(&remote.to_json().unwrap()).unwrap(),
            remote
        );
    }

    #[test]
    fn rtmp_e_sem_transport_sao_unsupported() {
        assert!(matches!(
            RemoteParams::parse(r#"{"stream":true}"#),
            Err(CallError::UnsupportedMode(_))
        ));
        assert!(matches!(
            RemoteParams::parse(r#"{"audio":{}}"#),
            Err(CallError::UnsupportedMode(_))
        ));
        assert!(RemoteParams::parse("não-json").is_err());
    }

    #[test]
    fn estado_join_rejoin_leave_e_participantes() {
        let mut call = GroupCall::new();
        assert_eq!(call.begin_join(42).unwrap(), 1);
        call.on_connection(REMOTE).unwrap();
        assert_eq!(call.state().name(), "joined");

        let ana = Participant {
            peer: PeerRef::User {
                id: 7,
                access_hash: 9,
            },
            source: Some(777),
            date: 1,
            active_date: Some(2),
            volume: Some(10_000),
            muted: false,
            can_self_unmute: true,
            just_joined: false,
            video: None,
            presentation: None,
        };
        call.upsert_participants(vec![ana]);
        assert_eq!(call.peer_by_source(777).unwrap().key(), "user:7");

        // Fonte não reconhecida -> rejoin com backoff.
        assert_eq!(call.on_check_sources(&[1, 2]), Some(2));
        assert_eq!(call.state().name(), "rejoining");
        assert_eq!(call.begin_join(43).unwrap(), 2);
        // SSRC duplicado -> rejoin de novo, sem falhar.
        call.on_join_failed("GROUPCALL_SSRC_DUPLICATE_MUCH", true);
        assert_eq!(call.state().name(), "rejoining");
        assert_eq!(call.begin_join(44).unwrap(), 3);
        call.on_connection(REMOTE).unwrap();
        assert_eq!(call.begin_leave().unwrap(), 44);
        call.on_left();
        assert_eq!(call.state().name(), "left");
        assert_eq!(call.participant_count(), 0);
    }

    #[test]
    fn backoff_tem_teto() {
        assert_eq!(GroupCall::backoff_secs(1), 1);
        assert_eq!(GroupCall::backoff_secs(3), 4);
        assert_eq!(GroupCall::backoff_secs(99), 30);
    }

    #[test]
    fn join_com_video_anuncia_sim_fid_e_pts() {
        let fp = Fingerprint::new_sha256(
            "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99",
            "active",
        );
        let (join, pairs) = JoinPayload::audio(111, "ufrag", "pwd", fp).with_video(1000, 3);
        assert_eq!(pairs, vec![(1000, 1001), (1002, 1003), (1004, 1005)]);
        let json = join.to_json().unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["ssrc-groups"][0]["semantics"], "SIM");
        assert_eq!(value["ssrc-groups"][0]["sources"][2], 1004);
        assert_eq!(value["ssrc-groups"][1]["semantics"], "FID");
        let names: Vec<&str> = value["payload-types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["opus", "VP8", "rtx", "VP9", "rtx"]);
        // Resposta do SFU com seção video: PTs pinados diferentes.
        let remote = RemoteParams::parse(
            r#"{"transport":{"ufrag":"u","pwd":"p","fingerprints":[{"hash":"sha-256","setup":"passive","fingerprint":"AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99"}],"candidates":[]},
                "video":{"endpoint":"cam1","payload-types":[
                  {"id":100,"name":"VP8","clockrate":90000},
                  {"id":101,"name":"rtx","clockrate":90000,"parameters":{"apt":"100"}}]}}"#,
        )
        .unwrap();
        let video = remote.video.unwrap();
        assert_eq!(video.vp8_payload_type(), Some(100));
        assert_eq!(video.rtx_payload_type(100), Some(101));
        // ParticipantVideo: primários do SIM + RTX do FID.
        let pv = ParticipantVideo {
            endpoint: "cam1".into(),
            ssrcs: vec![],
            ssrc_groups: vec![
                SsrcGroup {
                    semantics: "SIM".into(),
                    sources: vec![10, 12, 14],
                },
                SsrcGroup {
                    semantics: "FID".into(),
                    sources: vec![10, 11],
                },
                SsrcGroup {
                    semantics: "FID".into(),
                    sources: vec![12, 13],
                },
            ],
        };
        assert_eq!(pv.primary_ssrcs(), vec![10, 12, 14]);
        assert_eq!(pv.rtx_ssrc_for(12), Some(13));
    }
}
