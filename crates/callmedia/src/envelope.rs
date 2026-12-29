//! Envelope JSON do group call (substitui o SDP).
//!
//! Forma idêntica à da frente de sinalização (`crates/calls/src/group.rs`,
//! campo a campo) p/ o coordenador ligar as duas sem tradução:
//! nós enviamos `{ssrc, ufrag, pwd, fingerprints}` no
//! `phone.joinGroupCall`; o SFU responde em
//! `updateGroupCallConnection.params` com
//! `{transport:{ufrag,pwd,fingerprints,candidates}, audio:{payload-types,
//! rtp-hdrexts}}`. Tipos duplicados de propósito: este crate não depende
//! do crate de sinalização (integração é do coordenador).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::video::VideoCodec;
use crate::{MediaError, Result, DEFAULT_OPUS_PT, DEFAULT_VP8_PT, DEFAULT_VP9_PT};

fn invalid(field: &str, why: impl Into<String>) -> MediaError {
    MediaError::Envelope(format!("{field}: {}", why.into()))
}

/// Fingerprint DTLS (`hash` ex. "sha-256", `setup` active/passive/actpass).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub hash: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub setup: String,
}

impl Fingerprint {
    /// Bytes do digest ("AA:BB:..." -> bytes) p/ o str0m.
    pub fn digest_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for part in self.fingerprint.split(':') {
            let byte = u8::from_str_radix(part, 16)
                .map_err(|_| invalid("fingerprints", format!("hex inválido: {part:?}")))?;
            out.push(byte);
        }
        let expected = match self.hash.to_ascii_lowercase().as_str() {
            "sha-256" => 32,
            "sha-1" => 20,
            other => {
                return Err(invalid(
                    "fingerprints.hash",
                    format!("{other} não suportado"),
                ))
            }
        };
        if out.len() != expected {
            return Err(invalid(
                "fingerprints",
                format!("{} tem {} bytes, esperado {expected}", self.hash, out.len()),
            ));
        }
        Ok(out)
    }

    fn validate(&self) -> Result<()> {
        if self.hash.is_empty() || self.fingerprint.is_empty() {
            return Err(invalid("fingerprints", "hash/fingerprint vazios"));
        }
        self.digest_bytes()?;
        Ok(())
    }
}

/// Payload type RTP da seção de mídia (ex.: opus 111/48000/2).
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

/// Feedback RTCP de um payload type (`rtcp-fbs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtcpFb {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtype: String,
}

impl PayloadType {
    pub fn is_opus(&self) -> bool {
        self.name.eq_ignore_ascii_case("opus")
    }

    pub fn video_codec(&self) -> Option<VideoCodec> {
        VideoCodec::from_name(&self.name)
    }

    pub fn is_rtx(&self) -> bool {
        self.name.eq_ignore_ascii_case("rtx")
    }

    /// PT primário que este RTX repara (`parameters.apt`).
    pub fn apt(&self) -> Option<u8> {
        self.parameters.get("apt").and_then(|v| v.parse().ok())
    }
}

/// Grupo de SSRCs do join (`ssrc-groups`: SIM simulcast, FID RTX).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SsrcGroup {
    pub semantics: String,
    pub sources: Vec<u32>,
}

/// PTs de vídeo pinados pelo SFU (VP8/VP9 + RTX de cada um).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPayloadTypes {
    pub vp8: Option<u8>,
    pub vp8_rtx: Option<u8>,
    pub vp9: Option<u8>,
    pub vp9_rtx: Option<u8>,
}

impl VideoPayloadTypes {
    /// Defaults libwebrtc quando o SFU não anuncia seção de vídeo.
    pub fn defaults() -> Self {
        Self {
            vp8: Some(DEFAULT_VP8_PT),
            vp8_rtx: Some(DEFAULT_VP8_PT + 1),
            vp9: Some(DEFAULT_VP9_PT),
            vp9_rtx: Some(DEFAULT_VP9_PT + 1),
        }
    }

    pub fn pt_for(&self, codec: VideoCodec) -> Option<u8> {
        match codec {
            VideoCodec::Vp8 => self.vp8,
            VideoCodec::Vp9 => self.vp9,
        }
    }

    pub fn rtx_for(&self, codec: VideoCodec) -> Option<u8> {
        match codec {
            VideoCodec::Vp8 => self.vp8_rtx,
            VideoCodec::Vp9 => self.vp9_rtx,
        }
    }

    /// Codec pelo PT recebido (primário ou RTX).
    pub fn codec_for_pt(&self, pt: u8) -> Option<(VideoCodec, bool)> {
        if self.vp8 == Some(pt) {
            Some((VideoCodec::Vp8, false))
        } else if self.vp8_rtx == Some(pt) {
            Some((VideoCodec::Vp8, true))
        } else if self.vp9 == Some(pt) {
            Some((VideoCodec::Vp9, false))
        } else if self.vp9_rtx == Some(pt) {
            Some((VideoCodec::Vp9, true))
        } else {
            None
        }
    }

    /// Codec preferido de envio: VP8 (primário do Telegram) se
    /// anunciado, senão VP9.
    pub fn preferred(&self) -> Option<VideoCodec> {
        if self.vp8.is_some() {
            Some(VideoCodec::Vp8)
        } else if self.vp9.is_some() {
            Some(VideoCodec::Vp9)
        } else {
            None
        }
    }
}

/// Extensão de header RTP (`rtp-hdrexts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtpHdrExt {
    pub id: u8,
    pub uri: String,
}

/// Candidate ICE do SFU (números vêm como strings do servidor).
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
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Candidate {
    pub fn is_udp(&self) -> bool {
        self.protocol.eq_ignore_ascii_case("udp")
    }

    /// Linha `candidate:...` RFC 5245 p/ `str0m::Candidate::from_sdp_string`.
    /// Só UDP/host/srflx/relay com ip+porta válidos; TCP é recusado
    /// (SFU do Telegram é UDP; TCP exigiria tcptype que o envelope não traz).
    pub fn to_sdp_candidate(&self) -> Result<String> {
        if !self.is_udp() {
            return Err(invalid(
                "candidates.protocol",
                format!("{:?} não suportado (só udp)", self.protocol),
            ));
        }
        let port: u16 = self
            .port
            .parse()
            .map_err(|_| invalid("candidates.port", format!("{:?}", self.port)))?;
        if port == 0 {
            return Err(invalid("candidates.port", "0"));
        }
        let ip: std::net::IpAddr = self
            .ip
            .parse()
            .map_err(|_| invalid("candidates.ip", format!("{:?}", self.ip)))?;
        let kind = match self.kind.to_ascii_lowercase().as_str() {
            "host" => "host",
            "srflx" => "srflx",
            "relay" => "relay",
            other => return Err(invalid("candidates.type", format!("{other:?}"))),
        };
        let foundation = if self.foundation.is_empty() {
            "1"
        } else {
            &self.foundation
        };
        let component = if self.component.is_empty() {
            "1"
        } else {
            &self.component
        };
        let priority: u32 = self.priority.parse().unwrap_or(2_130_706_431);
        Ok(format!(
            "candidate:{foundation} {component} udp {priority} {ip} {port} typ {kind}"
        ))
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

/// Seção de mídia da resposta (`audio`).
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssrcs: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_sources: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl MediaSection {
    /// PT de opus pinado pelo SFU (default 111 se a seção não disser).
    pub fn opus_payload_type(&self) -> u8 {
        self.payload_types
            .iter()
            .find(|p| p.is_opus())
            .map(|p| p.id)
            .unwrap_or(DEFAULT_OPUS_PT)
    }

    /// Id da extensão ssrc-audio-level, se anunciada.
    pub fn audio_level_ext_id(&self) -> Option<u8> {
        self.ext_id("urn:ietf:params:rtp-hdrext:ssrc-audio-level")
    }

    pub fn ext_id(&self, uri: &str) -> Option<u8> {
        self.rtp_hdrexts.iter().find(|e| e.uri == uri).map(|e| e.id)
    }

    /// PTs de vídeo desta seção (VP8/VP9 + RTX via `apt`).
    pub fn video_payload_types(&self) -> VideoPayloadTypes {
        let mut out = VideoPayloadTypes {
            vp8: None,
            vp8_rtx: None,
            vp9: None,
            vp9_rtx: None,
        };
        for pt in &self.payload_types {
            match pt.video_codec() {
                Some(VideoCodec::Vp8) => out.vp8 = Some(pt.id),
                Some(VideoCodec::Vp9) => out.vp9 = Some(pt.id),
                None => {}
            }
        }
        for pt in &self.payload_types {
            if pt.is_rtx() {
                match pt.apt() {
                    Some(apt) if out.vp8 == Some(apt) => out.vp8_rtx = Some(pt.id),
                    Some(apt) if out.vp9 == Some(apt) => out.vp9_rtx = Some(pt.id),
                    _ => {}
                }
            }
        }
        out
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
    pub fn parse(json: &str) -> Result<Self> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| MediaError::Envelope(e.to_string()))?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid("params", "não é objeto JSON"))?;
        if obj.get("stream").and_then(Value::as_bool) == Some(true) || obj.contains_key("rtmp") {
            return Err(invalid("params", "modo RTMP/stream não é chamada WebRTC"));
        }
        if !obj.contains_key("transport") {
            return Err(invalid("params", "sem transport (conference E2E?)"));
        }
        let parsed: Self =
            serde_json::from_value(value).map_err(|e| MediaError::Envelope(e.to_string()))?;
        if parsed.transport.ufrag.is_empty() || parsed.transport.pwd.is_empty() {
            return Err(invalid("transport", "ufrag/pwd do SFU vazios"));
        }
        if parsed.transport.fingerprints.is_empty() {
            return Err(invalid("transport.fingerprints", "SFU sem fingerprint"));
        }
        for fp in &parsed.transport.fingerprints {
            fp.validate()?;
        }
        if parsed.transport.candidates.is_empty() {
            return Err(invalid("transport.candidates", "SFU sem candidates"));
        }
        Ok(parsed)
    }

    /// Fingerprint preferido (sha-256 primeiro).
    pub fn fingerprint(&self) -> &Fingerprint {
        self.transport
            .fingerprints
            .iter()
            .find(|f| f.hash.eq_ignore_ascii_case("sha-256"))
            .unwrap_or(&self.transport.fingerprints[0])
    }

    /// Nós somos DTLS client (active) salvo se o SFU disser "active"
    /// (ele inicia) — no Telegram o SFU vem "passive".
    pub fn local_dtls_active(&self) -> bool {
        !self.fingerprint().setup.eq_ignore_ascii_case("active")
    }

    pub fn opus_payload_type(&self) -> u8 {
        self.audio
            .as_ref()
            .map(|a| a.opus_payload_type())
            .unwrap_or(DEFAULT_OPUS_PT)
    }

    pub fn audio_level_ext_id(&self) -> Option<u8> {
        self.audio.as_ref().and_then(|a| a.audio_level_ext_id())
    }

    /// PTs de vídeo pinados pelo SFU (defaults se sem seção).
    pub fn video_payload_types(&self) -> VideoPayloadTypes {
        match &self.video {
            Some(video) => {
                let pts = video.video_payload_types();
                if pts.preferred().is_some() {
                    pts
                } else {
                    VideoPayloadTypes::defaults()
                }
            }
            None => VideoPayloadTypes::defaults(),
        }
    }

    /// Endpoint de vídeo do SFU (`video.endpoint`), se anunciado.
    pub fn video_endpoint(&self) -> Option<&str> {
        self.video.as_ref().and_then(|v| v.endpoint.as_deref())
    }

    /// Extensões RTP anunciadas (áudio + vídeo), p/ pinar no str0m.
    pub fn rtp_extensions(&self) -> Vec<RtpHdrExt> {
        let mut out = Vec::new();
        for section in [&self.audio, &self.video].into_iter().flatten() {
            for ext in &section.rtp_hdrexts {
                if !out.iter().any(|e: &RtpHdrExt| e.id == ext.id) {
                    out.push(ext.clone());
                }
            }
        }
        out
    }
}

/// O que nós anunciamos no join: identidade local gerada pelo
/// transporte. Com vídeo, `ssrc-groups` anuncia as camadas
/// simulcast (SIM) e os pares FID (primário+RTX) — é assim que o
/// SFU sabe nossos SSRCs de vídeo; sem isso ele descarta o vídeo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalJoin {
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

impl LocalJoin {
    /// Acrescenta o anúncio de vídeo: camadas simulcast a partir de
    /// `video_ssrc_base` (layer i: primário base+2i, RTX base+2i+1),
    /// payload-types VP8/VP9/rtx e extensões que falamos. Devolve os
    /// SSRCs (primário, rtx) por camada.
    pub fn with_video(mut self, video_ssrc_base: u32, layers: usize) -> (Self, Vec<(u32, u32)>) {
        let layers = layers.clamp(1, 3);
        let mut pairs = Vec::new();
        for i in 0..layers {
            let primary = video_ssrc_base.wrapping_add((i as u32) * 2);
            pairs.push((primary, primary.wrapping_add(1)));
        }
        if layers > 1 {
            self.ssrc_groups.push(SsrcGroup {
                semantics: "SIM".into(),
                sources: pairs.iter().map(|(p, _)| *p).collect(),
            });
        }
        for (primary, rtx) in &pairs {
            self.ssrc_groups.push(SsrcGroup {
                semantics: "FID".into(),
                sources: vec![*primary, *rtx],
            });
        }
        self.payload_types = video_payload_types_announce();
        self.rtp_hdrexts = rtp_extensions_announce();
        (self, pairs)
    }

    /// Acrescenta o anúncio do screencast (segundo conteúdo de
    /// vídeo, SSRC próprio): par FID (primário+RTX) fora do grupo
    /// SIM da câmera — é assim que o SFU distingue tela de camada
    /// simulcast. Sem câmera anunciada, traz payload-types/extensões
    /// junto (tela sozinha também é conteúdo válido).
    pub fn with_screencast(mut self, primary: u32, rtx: u32) -> Self {
        self.ssrc_groups.push(SsrcGroup {
            semantics: "FID".into(),
            sources: vec![primary, rtx],
        });
        if self.payload_types.is_empty() {
            self.payload_types = video_payload_types_announce();
            self.rtp_hdrexts = rtp_extensions_announce();
        }
        self
    }

    /// JSON p/ o `params` (DataJSON) do `phone.joinGroupCall`.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| MediaError::Envelope(e.to_string()))
    }
}

/// Payload-types que anunciamos (opus + VP8/VP9/rtx, PTs libwebrtc;
/// o SFU pina os dele na resposta e quem manda é a resposta).
pub fn video_payload_types_announce() -> Vec<PayloadType> {
    let fb = |kind: &str, subtype: &str| RtcpFb {
        kind: kind.into(),
        subtype: subtype.into(),
    };
    let video_fbs = vec![
        fb("goog-remb", ""),
        fb("transport-cc", ""),
        fb("ccm", "fir"),
        fb("nack", ""),
        fb("nack", "pli"),
    ];
    let mut opus_params = BTreeMap::new();
    opus_params.insert("minptime".into(), "10".into());
    opus_params.insert("useinbandfec".into(), "1".into());
    let rtx = |id: u8, apt: u8| {
        let mut parameters = BTreeMap::new();
        parameters.insert("apt".into(), apt.to_string());
        PayloadType {
            id,
            name: "rtx".into(),
            clockrate: 90_000,
            channels: 0,
            parameters,
            rtcp_fbs: Vec::new(),
        }
    };
    vec![
        PayloadType {
            id: DEFAULT_OPUS_PT,
            name: "opus".into(),
            clockrate: 48_000,
            channels: 2,
            parameters: opus_params,
            rtcp_fbs: vec![fb("transport-cc", "")],
        },
        PayloadType {
            id: DEFAULT_VP8_PT,
            name: "VP8".into(),
            clockrate: 90_000,
            channels: 0,
            parameters: BTreeMap::new(),
            rtcp_fbs: video_fbs.clone(),
        },
        rtx(DEFAULT_VP8_PT + 1, DEFAULT_VP8_PT),
        PayloadType {
            id: DEFAULT_VP9_PT,
            name: "VP9".into(),
            clockrate: 90_000,
            channels: 0,
            parameters: BTreeMap::new(),
            rtcp_fbs: video_fbs,
        },
        rtx(DEFAULT_VP9_PT + 1, DEFAULT_VP9_PT),
    ]
}

/// Extensões RTP que anunciamos (ids da tabela do tgcalls:
/// 1=audio-level, 2=abs-send-time, 3=transport-cc, 13=video-orientation).
pub fn rtp_extensions_announce() -> Vec<RtpHdrExt> {
    vec![
        RtpHdrExt {
            id: 1,
            uri: "urn:ietf:params:rtp-hdrext:ssrc-audio-level".into(),
        },
        RtpHdrExt {
            id: 2,
            uri: "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time".into(),
        },
        RtpHdrExt {
            id: 3,
            uri: "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01".into(),
        },
        RtpHdrExt {
            id: 13,
            uri: "urn:3gpp:video-orientation".into(),
        },
    ]
}

/// Formata digest como "AA:BB:..." maiúsculo (forma do envelope).
pub fn format_fingerprint(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    pub(crate) const REMOTE: &str = r#"{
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
    fn parse_resposta_sfu() {
        let remote = RemoteParams::parse(REMOTE).unwrap();
        assert_eq!(remote.opus_payload_type(), 111);
        assert_eq!(remote.audio_level_ext_id(), Some(1));
        assert!(remote.local_dtls_active());
        assert_eq!(remote.fingerprint().digest_bytes().unwrap().len(), 32);
        let line = remote.transport.candidates[0].to_sdp_candidate().unwrap();
        assert_eq!(
            line,
            "candidate:1 1 udp 2130706431 91.108.56.1 14001 typ host"
        );
    }

    #[test]
    fn rejeita_stream_sem_transport_e_fingerprint_ruim() {
        assert!(RemoteParams::parse(r#"{"stream":true}"#).is_err());
        assert!(RemoteParams::parse(r#"{"audio":{}}"#).is_err());
        let bad = REMOTE.replace("11:22:33", "zz:22:33");
        assert!(RemoteParams::parse(&bad).is_err());
    }

    #[test]
    fn secao_video_pts_e_join_com_video() {
        let json = REMOTE.replace(
            r#""audio":"#,
            r#""video": {"endpoint":"cam1","payload-types":[
              {"id":100,"name":"VP8","clockrate":90000},
              {"id":101,"name":"rtx","clockrate":90000,"parameters":{"apt":"100"}},
              {"id":102,"name":"VP9","clockrate":90000},
              {"id":103,"name":"rtx","clockrate":90000,"parameters":{"apt":"102"}}],
              "rtp-hdrexts":[{"id":2,"uri":"http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time"},
                             {"id":13,"uri":"urn:3gpp:video-orientation"}]},
            "audio":"#,
        );
        let remote = RemoteParams::parse(&json).unwrap();
        let pts = remote.video_payload_types();
        assert_eq!(pts.vp8, Some(100));
        assert_eq!(pts.vp8_rtx, Some(101));
        assert_eq!(pts.vp9, Some(102));
        assert_eq!(pts.preferred(), Some(VideoCodec::Vp8));
        assert_eq!(pts.codec_for_pt(103), Some((VideoCodec::Vp9, true)));
        assert_eq!(remote.video_endpoint(), Some("cam1"));
        assert_eq!(remote.rtp_extensions().len(), 3);

        let join = LocalJoin {
            ssrc: 111,
            ufrag: "u".into(),
            pwd: "p".into(),
            fingerprints: vec![],
            ssrc_groups: vec![],
            payload_types: vec![],
            rtp_hdrexts: vec![],
        };
        let (join, pairs) = join.with_video(1000, 3);
        assert_eq!(pairs, vec![(1000, 1001), (1002, 1003), (1004, 1005)]);
        let value: Value = serde_json::from_str(&join.to_json().unwrap()).unwrap();
        assert_eq!(value["ssrc-groups"][0]["semantics"], "SIM");
        assert_eq!(value["ssrc-groups"][0]["sources"][1], 1002);
        assert_eq!(value["ssrc-groups"][1]["semantics"], "FID");
        assert_eq!(value["payload-types"][1]["name"], "VP8");
    }

    #[test]
    fn pt_pinado_diferente_e_candidate_tcp() {
        let json = REMOTE.replace("\"id\":111", "\"id\":96");
        assert_eq!(RemoteParams::parse(&json).unwrap().opus_payload_type(), 96);
        let mut cand = RemoteParams::parse(REMOTE).unwrap().transport.candidates[0].clone();
        cand.protocol = "tcp".to_string();
        assert!(cand.to_sdp_candidate().is_err());
    }
}
