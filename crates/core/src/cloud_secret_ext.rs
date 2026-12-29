//! Secret chats: reply/sticker **oficiais** + reação como extensão
//! declarada, sem quebrar compatibilidade com cliente oficial.
//!
//! ## Fonte primária
//! `https://core.telegram.org/schema/end-to-end` (conferido
//! 2026-12-25), schema E2E completo até a layer 216:
//! - `decryptedMessage#91cc4674 flags:# no_webpage:flags.1?true
//!   silent:flags.5?true random_id:long ttl:int message:string
//!   media:flags.9?DecryptedMessageMedia
//!   entities:flags.7?Vector<MessageEntity>
//!   via_bot_name:flags.11?string reply_to_random_id:flags.3?long
//!   grouped_id:flags.17?long` (layer 73; a de layer 45
//!   `#36b091de` é igual sem silent/no_webpage/grouped).
//!   ⇒ **Reply já é oficial** (`reply_to_random_id`), só não estava
//!   implementado aqui.
//! - Sticker em secret é **documento**: `decryptedMessageMediaDocument`
//!   (layer 45 `#7afe8ae2` size:int; layer 143 `#6abd9782` size:long)
//!   com `documentAttributeSticker#3a556302 alt:string
//!   stickerset:InputStickerSet` (`inputStickerSetEmpty#ffb62b95` |
//!   `inputStickerSetShortName#861cc8a0`), ou documento externo
//!   encaminhado `decryptedMessageMediaExternalDocument#fa95b0dd`
//!   (layer 23, "stickers for secret chats"). ⇒ sticker também é
//!   oficial; faltava escrever/ler o atributo.
//! - **Reação NÃO existe no schema E2E**: `DecryptedMessageAction`
//!   só tem TTL/read/delete/screenshot/flush/resend/notifyLayer/
//!   typing/requestKey/acceptKey/abortKey/commitKey/noop. Não há
//!   construtor de reação em nenhuma layer — reação "oficial" em
//!   secret é impossível sem inventar protocolo. Por isso aqui ela é
//!   **extensão declarada** ([`EXT_ACTION_REACTION`], construtor
//!   privado fora do schema): só é enviada a par que já provou falar
//!   a extensão (mandou uma) ou com opt-in explícito do usuário;
//!   para par oficial, a rota é fallback visível (emoji como reply
//!   de texto oficial) ou nada — nunca fingir que o oficial entendeu.
//!   Um cliente oficial que receba a ação desconhecida descarta a
//!   mensagem de serviço (o envelope de layer/seq continua válido);
//!   mesmo assim não mandamos sem negociação, por honestidade.
//!
//! ## Bug de compatibilidade que este módulo corrige (hook)
//! `secret.rs::write_inner` escreve `flags=0` **e** a mídia em
//! seguida; pelo schema, `flags.9` desligado = sem mídia, então um
//! par oficial lê texto sem mídia (bytes extras ignorados) e
//! `read_inner` lê mídia incondicionalmente, quebrando texto puro
//! oficial (flags sem mídia). Hook exato (não editado nesta frente):
//! em `crates/core/src/secret.rs`, `write_inner`/`read_inner` passam
//! a delegar p/ [`serialize_decrypted_message`] /
//! [`parse_decrypted_message`] mapeando `SecretInner::Text` ↔
//! [`SecretTextExt`] (media `Empty` ⇒ `media: None`), e
//! `SecretStoredMessage` ganha `reply_to_random_id: Option<i64>` +
//! `sticker_alt: Option<String>` (serde default). Até lá, este
//! módulo é a implementação provada por teste, pronta p/ ligar.

/// `decryptedMessage` layer ≥73.
pub const CTOR_MESSAGE: u32 = 0x91cc_4674;
/// `decryptedMessage` layer 45–72.
pub const CTOR_MESSAGE_OLD: u32 = 0x36b0_91de;
/// `decryptedMessageService` layer ≥17.
pub const CTOR_SERVICE: u32 = 0x7316_4160;
const TL_VECTOR: u32 = 0x1cb5_c415;
const BOOL_TRUE: u32 = 0x9972_75b5;
const BOOL_FALSE: u32 = 0xbc79_9737;

/// Construtor **privado** da extensão de reação (fora do schema
/// oficial — ver cabeçalho). "REAC" em ASCII, sem colisão conhecida
/// com construtores E2E oficiais.
pub const EXT_ACTION_REACTION: u32 = 0x5245_4143;
/// Versão do payload da extensão.
pub const EXT_REACTION_VERSION: i32 = 1;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_VECTOR: i32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtError(pub String);
impl std::fmt::Display for ExtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "secret-ext: {}", self.0)
    }
}
impl std::error::Error for ExtError {}
pub type ExtResult<T> = Result<T, ExtError>;
fn err<T>(msg: impl Into<String>) -> ExtResult<T> {
    Err(ExtError(msg.into()))
}

// ---------------------------------------------------------------------
// Writer/Reader TL mínimos, limitados, sem unwrap
// ---------------------------------------------------------------------

struct Writer(Vec<u8>);
impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.u32(v as u32);
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, data: &[u8]) {
        let len = data.len();
        if len < 254 {
            self.0.push(len as u8);
            self.0.extend_from_slice(data);
            let pad = (4 - ((len + 1) % 4)) % 4;
            self.0.resize(self.0.len() + pad, 0);
        } else {
            self.0.push(254);
            self.0.extend_from_slice(&(len as u32).to_le_bytes()[..3]);
            self.0.extend_from_slice(data);
            let pad = (4 - (len % 4)) % 4;
            self.0.resize(self.0.len() + pad, 0);
        }
    }
    fn string(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn raw(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn need(&self, n: usize) -> ExtResult<()> {
        if self.offset.saturating_add(n) > self.data.len() {
            return err("fim inesperado dos dados");
        }
        Ok(())
    }
    fn u32(&mut self) -> ExtResult<u32> {
        self.need(4)?;
        let b = &self.data[self.offset..self.offset + 4];
        self.offset += 4;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> ExtResult<i32> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> ExtResult<i64> {
        self.need(8)?;
        let b = &self.data[self.offset..self.offset + 8];
        self.offset += 8;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn f64(&mut self) -> ExtResult<f64> {
        Ok(f64::from_bits(self.i64()? as u64))
    }
    fn bytes(&mut self) -> ExtResult<Vec<u8>> {
        self.need(1)?;
        let first = self.data[self.offset];
        self.offset += 1;
        let (len, header) = if first == 254 {
            self.need(3)?;
            let len = u32::from_le_bytes([
                self.data[self.offset],
                self.data[self.offset + 1],
                self.data[self.offset + 2],
                0,
            ]) as usize;
            self.offset += 3;
            (len, 4usize)
        } else {
            (first as usize, 1usize)
        };
        if len > MAX_BYTES {
            return err("bytes acima do teto");
        }
        self.need(len)?;
        let out = self.data[self.offset..self.offset + len].to_vec();
        self.offset += len;
        let pad = (4 - ((header + len) % 4)) % 4;
        self.need(pad)?;
        self.offset += pad;
        Ok(out)
    }
    fn string(&mut self) -> ExtResult<String> {
        String::from_utf8(self.bytes()?).map_err(|_| ExtError("string não-UTF8".into()))
    }
    fn vector_header(&mut self) -> ExtResult<i32> {
        if self.u32()? != TL_VECTOR {
            return err("esperado Vector");
        }
        let count = self.i32()?;
        if !(0..=MAX_VECTOR).contains(&count) {
            return err("Vector com contagem absurda");
        }
        Ok(count)
    }
}

// ---------------------------------------------------------------------
// Mídia / atributos de documento
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StickerSetRef {
    Empty,
    ShortName(String),
    /// `inputStickerSetID#95095c55` (schema principal; aceito na
    /// leitura, não emitido — secret oficial usa empty/short_name).
    Id {
        id: i64,
        access_hash: i64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum DocAttr {
    ImageSize {
        w: i32,
        h: i32,
    },
    Animated,
    Sticker {
        alt: String,
        stickerset: StickerSetRef,
    },
    Video {
        round: bool,
        duration: i32,
        w: i32,
        h: i32,
    },
    Audio {
        voice: bool,
        duration: i32,
        title: Option<String>,
        performer: Option<String>,
        waveform: Option<Vec<u8>>,
    },
    Filename(String),
    /// Atributo fora do schema E2E conhecido: bytes crus preservados
    /// p/ re-serializar sem perda; leitura dos seguintes continua só
    /// se o chamador aceitar (aqui paramos: tamanho desconhecido).
    Unknown {
        ctor: u32,
    },
}

fn write_doc_attr(w: &mut Writer, attr: &DocAttr) -> ExtResult<()> {
    match attr {
        DocAttr::ImageSize { w: iw, h } => {
            w.u32(0x6c37_c15c);
            w.i32(*iw);
            w.i32(*h);
        }
        DocAttr::Animated => w.u32(0x11b5_8939),
        DocAttr::Sticker { alt, stickerset } => {
            w.u32(0x3a55_6302);
            w.string(alt);
            match stickerset {
                StickerSetRef::Empty => w.u32(0xffb6_2b95),
                StickerSetRef::ShortName(name) => {
                    w.u32(0x861c_c8a0);
                    w.string(name);
                }
                StickerSetRef::Id { id, access_hash } => {
                    w.u32(0x9509_5c55);
                    w.i64(*id);
                    w.i64(*access_hash);
                }
            }
        }
        DocAttr::Video {
            round,
            duration,
            w: vw,
            h,
        } => {
            w.u32(0x0ef0_2ce6);
            w.u32(if *round { 1 } else { 0 });
            w.i32(*duration);
            w.i32(*vw);
            w.i32(*h);
        }
        DocAttr::Audio {
            voice,
            duration,
            title,
            performer,
            waveform,
        } => {
            w.u32(0x9852_f9c6);
            let mut flags = 0u32;
            if title.is_some() {
                flags |= 1;
            }
            if performer.is_some() {
                flags |= 2;
            }
            if waveform.is_some() {
                flags |= 4;
            }
            if *voice {
                flags |= 1 << 10;
            }
            w.u32(flags);
            w.i32(*duration);
            if let Some(t) = title {
                w.string(t);
            }
            if let Some(p) = performer {
                w.string(p);
            }
            if let Some(wf) = waveform {
                w.bytes(wf);
            }
        }
        DocAttr::Filename(name) => {
            w.u32(0x1559_0068);
            w.string(name);
        }
        DocAttr::Unknown { ctor } => {
            return err(format!(
                "atributo desconhecido {ctor:#x} não pode ser re-escrito sem bytes crus"
            ))
        }
    }
    Ok(())
}

fn read_doc_attr(r: &mut Reader) -> ExtResult<DocAttr> {
    let ctor = r.u32()?;
    Ok(match ctor {
        0x6c37_c15c => DocAttr::ImageSize {
            w: r.i32()?,
            h: r.i32()?,
        },
        0x11b5_8939 => DocAttr::Animated,
        0xfb0a_5727 => DocAttr::Sticker {
            // layer 8: sem campos
            alt: String::new(),
            stickerset: StickerSetRef::Empty,
        },
        0x3a55_6302 => {
            let alt = r.string()?;
            let stickerset = match r.u32()? {
                0xffb6_2b95 => StickerSetRef::Empty,
                0x861c_c8a0 => StickerSetRef::ShortName(r.string()?),
                0x9509_5c55 => StickerSetRef::Id {
                    id: r.i64()?,
                    access_hash: r.i64()?,
                },
                other => return err(format!("stickerset desconhecido {other:#x}")),
            };
            DocAttr::Sticker { alt, stickerset }
        }
        0x5910_cccb => DocAttr::Video {
            // layer 23: duration w h (sem flags)
            round: false,
            duration: r.i32()?,
            w: r.i32()?,
            h: r.i32()?,
        },
        0x0ef0_2ce6 => {
            let flags = r.u32()?;
            DocAttr::Video {
                round: flags & 1 != 0,
                duration: r.i32()?,
                w: r.i32()?,
                h: r.i32()?,
            }
        }
        0x0514_48e5 => DocAttr::Audio {
            voice: false,
            duration: r.i32()?,
            title: None,
            performer: None,
            waveform: None,
        },
        0xded2_18e0 => DocAttr::Audio {
            voice: false,
            duration: r.i32()?,
            title: Some(r.string()?),
            performer: Some(r.string()?),
            waveform: None,
        },
        0x9852_f9c6 => {
            let flags = r.u32()?;
            let duration = r.i32()?;
            let title = if flags & 1 != 0 {
                Some(r.string()?)
            } else {
                None
            };
            let performer = if flags & 2 != 0 {
                Some(r.string()?)
            } else {
                None
            };
            let waveform = if flags & 4 != 0 {
                Some(r.bytes()?)
            } else {
                None
            };
            DocAttr::Audio {
                voice: flags & (1 << 10) != 0,
                duration,
                title,
                performer,
                waveform,
            }
        }
        0x1559_0068 => DocAttr::Filename(r.string()?),
        other => DocAttr::Unknown { ctor: other },
    })
}

fn read_doc_attrs(r: &mut Reader) -> ExtResult<(Vec<DocAttr>, Vec<u8>)> {
    let start = r.offset;
    let count = r.vector_header()?;
    let mut attrs = Vec::new();
    for _ in 0..count {
        let attr = read_doc_attr(r)?;
        let unknown = matches!(attr, DocAttr::Unknown { .. });
        attrs.push(attr);
        if unknown {
            // Sem saber o tamanho, não dá p/ continuar com segurança.
            return err("atributo de documento desconhecido no meio do vetor");
        }
    }
    Ok((attrs, r.data[start..r.offset].to_vec()))
}

fn write_doc_attrs(w: &mut Writer, attrs: &[DocAttr], raw: Option<&[u8]>) -> ExtResult<()> {
    if let Some(raw) = raw {
        w.raw(raw);
        return Ok(());
    }
    w.u32(TL_VECTOR);
    w.i32(attrs.len() as i32);
    for attr in attrs {
        write_doc_attr(w, attr)?;
    }
    Ok(())
}

/// Mídia de mensagem secreta (construtores oficiais do schema E2E).
#[derive(Debug, Clone, PartialEq)]
pub enum SecretMediaExt {
    Empty,
    Photo {
        thumb: Vec<u8>,
        thumb_w: i32,
        thumb_h: i32,
        w: i32,
        h: i32,
        size: i32,
        key: Vec<u8>,
        iv: Vec<u8>,
        caption: String,
    },
    Document {
        thumb: Vec<u8>,
        thumb_w: i32,
        thumb_h: i32,
        mime_type: String,
        size: i64,
        key: Vec<u8>,
        iv: Vec<u8>,
        attrs: Vec<DocAttr>,
        /// Vetor de atributos cru como veio (re-serialização fiel).
        attrs_raw: Option<Vec<u8>>,
        caption: String,
    },
    /// Documento não-E2E encaminhado (sticker de chat normal, etc.).
    ExternalDocument {
        id: i64,
        access_hash: i64,
        date: i32,
        mime_type: String,
        size: i32,
        /// `PhotoSize` cru (construtor + campos), preservado.
        thumb_raw: Vec<u8>,
        dc_id: i32,
        attrs: Vec<DocAttr>,
        attrs_raw: Option<Vec<u8>>,
    },
    GeoPoint {
        lat: f64,
        long: f64,
    },
    Contact {
        phone_number: String,
        first_name: String,
        last_name: String,
        user_id: i32,
    },
    Venue {
        lat: f64,
        long: f64,
        title: String,
        address: String,
        provider: String,
        venue_id: String,
    },
    WebPage {
        url: String,
    },
    /// Vídeo/áudio antigos e futuros: bytes crus do construtor em
    /// diante **só** quando é o último campo legível; aqui guardamos
    /// o resto inteiro p/ não perder, e a leitura para (declarado:
    /// entidades/reply depois de mídia desconhecida não são lidos).
    Unknown {
        ctor: u32,
        rest: Vec<u8>,
    },
}

impl SecretMediaExt {
    /// Se for sticker (documento/external com atributo sticker),
    /// devolve (alt, stickerset).
    pub fn sticker_info(&self) -> Option<(&str, &StickerSetRef)> {
        let attrs = match self {
            SecretMediaExt::Document { attrs, .. } => attrs,
            SecretMediaExt::ExternalDocument { attrs, .. } => attrs,
            _ => return None,
        };
        attrs.iter().find_map(|a| match a {
            DocAttr::Sticker { alt, stickerset } => Some((alt.as_str(), stickerset)),
            _ => None,
        })
    }
    pub fn is_sticker(&self) -> bool {
        self.sticker_info().is_some()
    }
}

/// Monta mídia de sticker E2E oficial: documento cifrado (arquivo já
/// cifrado pelo chamador com key/iv, como foto/documento secret) +
/// `documentAttributeSticker`. Mime típico: `image/webp` (estático),
/// `application/x-tgsticker` (animado), `video/webm` (vídeo).
#[allow(clippy::too_many_arguments)]
pub fn sticker_document(
    thumb: Vec<u8>,
    thumb_w: i32,
    thumb_h: i32,
    mime_type: &str,
    size: i64,
    key: Vec<u8>,
    iv: Vec<u8>,
    alt: &str,
    stickerset: StickerSetRef,
    w: i32,
    h: i32,
) -> SecretMediaExt {
    SecretMediaExt::Document {
        thumb,
        thumb_w,
        thumb_h,
        mime_type: mime_type.to_string(),
        size,
        key,
        iv,
        attrs: vec![
            DocAttr::ImageSize { w, h },
            DocAttr::Sticker {
                alt: alt.to_string(),
                stickerset,
            },
        ],
        attrs_raw: None,
        caption: String::new(),
    }
}

fn write_media(w: &mut Writer, media: &SecretMediaExt) -> ExtResult<()> {
    match media {
        SecretMediaExt::Empty => w.u32(0x089f_5c4a),
        SecretMediaExt::Photo {
            thumb,
            thumb_w,
            thumb_h,
            w: pw,
            h,
            size,
            key,
            iv,
            caption,
        } => {
            w.u32(0xf1fa_8d78);
            w.bytes(thumb);
            w.i32(*thumb_w);
            w.i32(*thumb_h);
            w.i32(*pw);
            w.i32(*h);
            w.i32(*size);
            w.bytes(key);
            w.bytes(iv);
            w.string(caption);
        }
        SecretMediaExt::Document {
            thumb,
            thumb_w,
            thumb_h,
            mime_type,
            size,
            key,
            iv,
            attrs,
            attrs_raw,
            caption,
        } => {
            // Layer 143 (size:long) só quando precisa; senão layer 45
            // (size:int), compatível com par layer 101.
            if *size > i64::from(i32::MAX) {
                w.u32(0x6abd_9782);
                w.bytes(thumb);
                w.i32(*thumb_w);
                w.i32(*thumb_h);
                w.string(mime_type);
                w.i64(*size);
            } else {
                w.u32(0x7afe_8ae2);
                w.bytes(thumb);
                w.i32(*thumb_w);
                w.i32(*thumb_h);
                w.string(mime_type);
                w.i32((*size).clamp(0, i64::from(i32::MAX)) as i32);
            }
            w.bytes(key);
            w.bytes(iv);
            write_doc_attrs(w, attrs, attrs_raw.as_deref())?;
            w.string(caption);
        }
        SecretMediaExt::ExternalDocument {
            id,
            access_hash,
            date,
            mime_type,
            size,
            thumb_raw,
            dc_id,
            attrs,
            attrs_raw,
        } => {
            w.u32(0xfa95_b0dd);
            w.i64(*id);
            w.i64(*access_hash);
            w.i32(*date);
            w.string(mime_type);
            w.i32(*size);
            w.raw(thumb_raw);
            w.i32(*dc_id);
            write_doc_attrs(w, attrs, attrs_raw.as_deref())?;
        }
        SecretMediaExt::GeoPoint { lat, long } => {
            w.u32(0x3548_0a59);
            w.f64(*lat);
            w.f64(*long);
        }
        SecretMediaExt::Contact {
            phone_number,
            first_name,
            last_name,
            user_id,
        } => {
            w.u32(0x588a_0a97);
            w.string(phone_number);
            w.string(first_name);
            w.string(last_name);
            w.i32(*user_id);
        }
        SecretMediaExt::Venue {
            lat,
            long,
            title,
            address,
            provider,
            venue_id,
        } => {
            w.u32(0x8a0d_f56f);
            w.f64(*lat);
            w.f64(*long);
            w.string(title);
            w.string(address);
            w.string(provider);
            w.string(venue_id);
        }
        SecretMediaExt::WebPage { url } => {
            w.u32(0xe505_11d8);
            w.string(url);
        }
        SecretMediaExt::Unknown { ctor, rest } => {
            w.u32(*ctor);
            w.raw(rest);
        }
    }
    Ok(())
}

/// Pula um `PhotoSize` (schema E2E layer 23) devolvendo os bytes crus.
fn read_photo_size_raw(r: &mut Reader) -> ExtResult<Vec<u8>> {
    let start = r.offset;
    let ctor = r.u32()?;
    match ctor {
        0x0e17_e23c => {
            // photoSizeEmpty: type:string
            let _ = r.string()?;
        }
        0x77bf_b61b => {
            // photoSize: type, location:FileLocation, w, h, size
            let _ = r.string()?;
            read_file_location(r)?;
            r.i32()?;
            r.i32()?;
            r.i32()?;
        }
        0xe9a7_34fa => {
            // photoCachedSize: type, location, w, h, bytes
            let _ = r.string()?;
            read_file_location(r)?;
            r.i32()?;
            r.i32()?;
            let _ = r.bytes()?;
        }
        other => return err(format!("PhotoSize desconhecido {other:#x}")),
    }
    Ok(r.data[start..r.offset].to_vec())
}

fn read_file_location(r: &mut Reader) -> ExtResult<()> {
    match r.u32()? {
        0x7c59_6b46 => {
            // fileLocationUnavailable: volume_id, local_id, secret
            r.i64()?;
            r.i32()?;
            r.i64()?;
        }
        0x53d6_9076 => {
            // fileLocation: dc_id, volume_id, local_id, secret
            r.i32()?;
            r.i64()?;
            r.i32()?;
            r.i64()?;
        }
        other => return err(format!("FileLocation desconhecido {other:#x}")),
    }
    Ok(())
}

fn read_media(r: &mut Reader) -> ExtResult<SecretMediaExt> {
    let ctor = r.u32()?;
    Ok(match ctor {
        0x089f_5c4a => SecretMediaExt::Empty,
        0xf1fa_8d78 | 0x3279_8a8c => {
            let thumb = r.bytes()?;
            let thumb_w = r.i32()?;
            let thumb_h = r.i32()?;
            let w = r.i32()?;
            let h = r.i32()?;
            let size = r.i32()?;
            let key = r.bytes()?;
            let iv = r.bytes()?;
            let caption = if ctor == 0xf1fa_8d78 {
                r.string()?
            } else {
                String::new()
            };
            SecretMediaExt::Photo {
                thumb,
                thumb_w,
                thumb_h,
                w,
                h,
                size,
                key,
                iv,
                caption,
            }
        }
        0x6abd_9782 | 0x7afe_8ae2 => {
            let thumb = r.bytes()?;
            let thumb_w = r.i32()?;
            let thumb_h = r.i32()?;
            let mime_type = r.string()?;
            let size = if ctor == 0x6abd_9782 {
                r.i64()?
            } else {
                i64::from(r.i32()?)
            };
            let key = r.bytes()?;
            let iv = r.bytes()?;
            let (attrs, attrs_raw) = read_doc_attrs(r)?;
            let caption = r.string()?;
            SecretMediaExt::Document {
                thumb,
                thumb_w,
                thumb_h,
                mime_type,
                size,
                key,
                iv,
                attrs,
                attrs_raw: Some(attrs_raw),
                caption,
            }
        }
        0xb095_434b => {
            // documento layer 8: file_name + mime, size:int, sem attrs
            let thumb = r.bytes()?;
            let thumb_w = r.i32()?;
            let thumb_h = r.i32()?;
            let file_name = r.string()?;
            let mime_type = r.string()?;
            let size = i64::from(r.i32()?);
            let key = r.bytes()?;
            let iv = r.bytes()?;
            SecretMediaExt::Document {
                thumb,
                thumb_w,
                thumb_h,
                mime_type,
                size,
                key,
                iv,
                attrs: vec![DocAttr::Filename(file_name)],
                attrs_raw: None,
                caption: String::new(),
            }
        }
        0xfa95_b0dd => {
            let id = r.i64()?;
            let access_hash = r.i64()?;
            let date = r.i32()?;
            let mime_type = r.string()?;
            let size = r.i32()?;
            let thumb_raw = read_photo_size_raw(r)?;
            let dc_id = r.i32()?;
            let (attrs, attrs_raw) = read_doc_attrs(r)?;
            SecretMediaExt::ExternalDocument {
                id,
                access_hash,
                date,
                mime_type,
                size,
                thumb_raw,
                dc_id,
                attrs,
                attrs_raw: Some(attrs_raw),
            }
        }
        0x3548_0a59 => SecretMediaExt::GeoPoint {
            lat: r.f64()?,
            long: r.f64()?,
        },
        0x588a_0a97 => SecretMediaExt::Contact {
            phone_number: r.string()?,
            first_name: r.string()?,
            last_name: r.string()?,
            user_id: r.i32()?,
        },
        0x8a0d_f56f => SecretMediaExt::Venue {
            lat: r.f64()?,
            long: r.f64()?,
            title: r.string()?,
            address: r.string()?,
            provider: r.string()?,
            venue_id: r.string()?,
        },
        0xe505_11d8 => SecretMediaExt::WebPage { url: r.string()? },
        other => SecretMediaExt::Unknown {
            ctor: other,
            rest: r.data[r.offset..].to_vec(),
        },
    })
}

// ---------------------------------------------------------------------
// decryptedMessage com flags corretas (reply oficial)
// ---------------------------------------------------------------------

/// Mensagem secreta de texto/mídia com todos os campos oficiais.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretTextExt {
    pub random_id: i64,
    pub ttl: i32,
    pub text: String,
    /// `None` = sem mídia (flags.9 desligado, texto puro oficial).
    pub media: Option<SecretMediaExt>,
    /// `Vector<MessageEntity>` cru (preservado sem interpretar).
    pub entities_raw: Option<Vec<u8>>,
    pub via_bot_name: Option<String>,
    /// Reply oficial: random_id da mensagem citada.
    pub reply_to_random_id: Option<i64>,
    pub grouped_id: Option<i64>,
    pub silent: bool,
    pub no_webpage: bool,
}

impl SecretTextExt {
    pub fn text(random_id: i64, ttl: i32, text: &str) -> Self {
        SecretTextExt {
            random_id,
            ttl,
            text: text.to_string(),
            media: None,
            entities_raw: None,
            via_bot_name: None,
            reply_to_random_id: None,
            grouped_id: None,
            silent: false,
            no_webpage: false,
        }
    }
    pub fn reply_to(mut self, target_random_id: i64) -> Self {
        self.reply_to_random_id = Some(target_random_id);
        self
    }
}

/// Serializa `decryptedMessage#91cc4674` com flags corretas, na
/// ordem oficial dos campos condicionais.
pub fn serialize_decrypted_message(msg: &SecretTextExt) -> ExtResult<Vec<u8>> {
    let mut flags = 0u32;
    if msg.no_webpage {
        flags |= 1 << 1;
    }
    if msg.reply_to_random_id.is_some() {
        flags |= 1 << 3;
    }
    if msg.silent {
        flags |= 1 << 5;
    }
    if msg.entities_raw.is_some() {
        flags |= 1 << 7;
    }
    if msg.media.is_some() {
        flags |= 1 << 9;
    }
    if msg.via_bot_name.is_some() {
        flags |= 1 << 11;
    }
    if msg.grouped_id.is_some() {
        flags |= 1 << 17;
    }
    let mut w = Writer(Vec::new());
    w.u32(CTOR_MESSAGE);
    w.u32(flags);
    w.i64(msg.random_id);
    w.i32(msg.ttl);
    w.string(&msg.text);
    if let Some(media) = &msg.media {
        write_media(&mut w, media)?;
    }
    if let Some(entities) = &msg.entities_raw {
        w.raw(entities);
    }
    if let Some(via) = &msg.via_bot_name {
        w.string(via);
    }
    if let Some(reply) = msg.reply_to_random_id {
        w.i64(reply);
    }
    if let Some(grouped) = msg.grouped_id {
        w.i64(grouped);
    }
    Ok(w.0)
}

/// Pula um `MessageEntity` conhecido devolvendo o vetor cru inteiro.
/// Entidades do schema E2E (layers 45/101/144) + comuns do principal
/// que um par oficial pode mandar.
fn read_entities_raw(r: &mut Reader) -> ExtResult<Vec<u8>> {
    let start = r.offset;
    let count = r.vector_header()?;
    for _ in 0..count {
        let ctor = r.u32()?;
        match ctor {
            // offset+length apenas
            0xbb92_ba95 | 0xfa04_579d | 0x6f63_5b0d | 0x6cef_8ac7 | 0x6ed0_2538 | 0x64e4_7562
            | 0xbd61_0bc9 | 0x826f_8b60 | 0x28a2_0571 | 0x9c4e_7e8b | 0xbf06_93d4 | 0x0020_d5d0
            | 0x32ca_960f => {
                r.i32()?;
                r.i32()?;
            }
            0x7392_4be0 => {
                // pre: offset length language
                r.i32()?;
                r.i32()?;
                let _ = r.string()?;
            }
            0x76a6_d327 => {
                // textUrl: offset length url
                r.i32()?;
                r.i32()?;
                let _ = r.string()?;
            }
            0x352d_ca58 => {
                // mentionName: offset length user_id:int
                r.i32()?;
                r.i32()?;
                r.i32()?;
            }
            0x208e_68c9 => {
                // inputMessageEntityMentionName: offset length user_id:InputUser
                r.i32()?;
                r.i32()?;
                skip_input_user(r)?;
            }
            0xc8cf_05f8 => {
                // customEmoji: offset length document_id:long
                r.i32()?;
                r.i32()?;
                r.i64()?;
            }
            0x7616_02c0 => {
                // bankCard: offset length
                r.i32()?;
                r.i32()?;
            }
            other => return err(format!("MessageEntity desconhecida {other:#x}")),
        }
    }
    Ok(r.data[start..r.offset].to_vec())
}

fn skip_input_user(r: &mut Reader) -> ExtResult<()> {
    match r.u32()? {
        0xb988_86cf | 0xf7c1_b13f => Ok(()), // empty / self
        0xf211_58c6 => {
            r.i64()?;
            r.i64()?;
            Ok(())
        }
        0xa87b_152a => {
            // fromMessage: peer:InputPeer msg_id from_id:InputUser
            skip_input_peer(r)?;
            r.i32()?;
            skip_input_user(r)
        }
        other => err(format!("InputUser desconhecido {other:#x}")),
    }
}

fn skip_input_peer(r: &mut Reader) -> ExtResult<()> {
    match r.u32()? {
        0x7f3b_18ea | 0x7da0_7ec9 => Ok(()), // empty / self
        0x35a9_5cb9 | 0x27bc_bcfc => {
            r.i64()?;
            Ok(())
        }
        0xdde6_33c6 | 0x9fd9_4728 => {
            r.i64()?;
            r.i64()?;
            Ok(())
        }
        other => err(format!("InputPeer desconhecido {other:#x}")),
    }
}

/// Lê `decryptedMessage` (layer 73 ou 45) respeitando as flags —
/// texto puro oficial (sem mídia) lê certo, reply/entities/grouped
/// são recuperados.
pub fn parse_decrypted_message(data: &[u8]) -> ExtResult<SecretTextExt> {
    if data.len() > MAX_BYTES {
        return err("mensagem acima do teto");
    }
    let mut r = Reader { data, offset: 0 };
    let ctor = r.u32()?;
    if ctor != CTOR_MESSAGE && ctor != CTOR_MESSAGE_OLD {
        return err(format!("decryptedMessage desconhecido {ctor:#x}"));
    }
    let flags = r.u32()?;
    let random_id = r.i64()?;
    let ttl = r.i32()?;
    let text = r.string()?;
    let media = if flags & (1 << 9) != 0 {
        Some(read_media(&mut r)?)
    } else {
        None
    };
    // Mídia desconhecida consumiu o resto: não há como ler o que vem
    // depois com segurança (declarado no tipo).
    let media_unknown = matches!(media, Some(SecretMediaExt::Unknown { .. }));
    let (entities_raw, via_bot_name, reply_to_random_id, grouped_id) = if media_unknown {
        (None, None, None, None)
    } else {
        let entities_raw = if flags & (1 << 7) != 0 {
            Some(read_entities_raw(&mut r)?)
        } else {
            None
        };
        let via_bot_name = if flags & (1 << 11) != 0 {
            Some(r.string()?)
        } else {
            None
        };
        let reply_to_random_id = if flags & (1 << 3) != 0 {
            Some(r.i64()?)
        } else {
            None
        };
        let grouped_id = if ctor == CTOR_MESSAGE && flags & (1 << 17) != 0 {
            Some(r.i64()?)
        } else {
            None
        };
        (entities_raw, via_bot_name, reply_to_random_id, grouped_id)
    };
    Ok(SecretTextExt {
        random_id,
        ttl,
        text,
        media,
        entities_raw,
        via_bot_name,
        reply_to_random_id,
        grouped_id,
        silent: ctor == CTOR_MESSAGE && flags & (1 << 5) != 0,
        no_webpage: ctor == CTOR_MESSAGE && flags & (1 << 1) != 0,
    })
}

// ---------------------------------------------------------------------
// Reação: extensão declarada + negociação + fallback oficial
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretReaction {
    pub target_random_id: i64,
    /// Emoji unicode ("" quando `removed` ou só custom).
    pub emoji: String,
    /// Custom emoji document_id (0 = nenhum).
    pub custom_emoji_id: i64,
    pub removed: bool,
}

/// Serializa a reação como `decryptedMessageService` com a ação
/// privada. Só mandar pela rota [`ReactionRoute::Extension`].
pub fn serialize_reaction_service(random_id: i64, reaction: &SecretReaction) -> Vec<u8> {
    let mut w = Writer(Vec::new());
    w.u32(CTOR_SERVICE);
    w.i64(random_id);
    w.u32(EXT_ACTION_REACTION);
    w.i32(EXT_REACTION_VERSION);
    w.i64(reaction.target_random_id);
    w.string(&reaction.emoji);
    w.i64(reaction.custom_emoji_id);
    w.u32(if reaction.removed {
        BOOL_TRUE
    } else {
        BOOL_FALSE
    });
    w.0
}

/// Lê uma ação de serviço: `Some(reação)` se for a extensão,
/// `None` se for ação oficial/outra (o chamador usa o parser
/// oficial do `secret.rs` p/ essas).
pub fn parse_reaction_service(data: &[u8]) -> ExtResult<Option<(i64, SecretReaction)>> {
    let mut r = Reader { data, offset: 0 };
    if r.u32()? != CTOR_SERVICE {
        return Ok(None);
    }
    let random_id = r.i64()?;
    if r.u32()? != EXT_ACTION_REACTION {
        return Ok(None);
    }
    let version = r.i32()?;
    if version != EXT_REACTION_VERSION {
        return err(format!("versão de reação desconhecida {version}"));
    }
    let target_random_id = r.i64()?;
    let emoji = r.string()?;
    let custom_emoji_id = r.i64()?;
    let removed = match r.u32()? {
        BOOL_TRUE => true,
        BOOL_FALSE => false,
        other => return err(format!("Bool inválido {other:#x}")),
    };
    Ok(Some((
        random_id,
        SecretReaction {
            target_random_id,
            emoji,
            custom_emoji_id,
            removed,
        },
    )))
}

/// Capacidade do par p/ a extensão (negociação honesta).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtCapability {
    /// O par já nos mandou uma reação da extensão (prova simétrica).
    pub peer_sent_extension: bool,
    /// Usuário ligou explicitamente "reação estendida neste chat".
    pub user_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionRoute {
    /// Mandar a ação privada (par entende).
    Extension,
    /// Par oficial: emoji como reply de texto (visível, compatível).
    EmojiReplyFallback,
    /// Não mandar nada (remoção de reação p/ par oficial, p.ex.).
    Unsupported,
}

pub fn reaction_route(cap: ExtCapability, reaction: &SecretReaction) -> ReactionRoute {
    if cap.peer_sent_extension || cap.user_enabled {
        ReactionRoute::Extension
    } else if reaction.removed || reaction.emoji.is_empty() {
        // Remover/custom sem extensão não tem representação oficial.
        ReactionRoute::Unsupported
    } else {
        ReactionRoute::EmojiReplyFallback
    }
}

/// Fallback oficial: o emoji como mensagem de texto citando o alvo.
pub fn reaction_fallback_message(
    random_id: i64,
    ttl: i32,
    reaction: &SecretReaction,
) -> SecretTextExt {
    SecretTextExt::text(random_id, ttl, &reaction.emoji).reply_to(reaction.target_random_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_puro_oficial_sem_midia_le_e_escreve() {
        // Fixture manual no formato oficial: flags=0, sem mídia.
        let mut w = Writer(Vec::new());
        w.u32(CTOR_MESSAGE);
        w.u32(0);
        w.i64(12345);
        w.i32(0);
        w.string("oi");
        let parsed = parse_decrypted_message(&w.0).expect("parse");
        assert_eq!(parsed.text, "oi");
        assert_eq!(parsed.media, None);
        assert_eq!(parsed.reply_to_random_id, None);
        // E a nossa escrita de texto puro é byte-idêntica.
        let ours =
            serialize_decrypted_message(&SecretTextExt::text(12345, 0, "oi")).expect("serialize");
        assert_eq!(ours, w.0);
    }

    #[test]
    fn reply_oficial_flags3_roundtrip() {
        let msg = SecretTextExt::text(777, 60, "resposta").reply_to(12345);
        let bytes = serialize_decrypted_message(&msg).expect("ser");
        // flags logo após o construtor: só o bit 3.
        assert_eq!(&bytes[4..8], &(1u32 << 3).to_le_bytes());
        let parsed = parse_decrypted_message(&bytes).expect("parse");
        assert_eq!(parsed, msg);
    }

    #[test]
    fn sticker_documento_oficial_roundtrip() {
        let media = sticker_document(
            vec![1, 2, 3],
            90,
            90,
            "image/webp",
            1234,
            vec![7u8; 32],
            vec![9u8; 32],
            "🔥",
            StickerSetRef::ShortName("HotCherry".into()),
            512,
            512,
        );
        assert!(media.is_sticker());
        let mut msg = SecretTextExt::text(42, 0, "");
        msg.media = Some(media);
        let bytes = serialize_decrypted_message(&msg).expect("ser");
        let parsed = parse_decrypted_message(&bytes).expect("parse");
        let parsed_media = parsed.media.as_ref().expect("media");
        assert!(parsed_media.is_sticker());
        let (alt, set) = parsed_media.sticker_info().expect("info");
        assert_eq!(alt, "🔥");
        assert_eq!(set, &StickerSetRef::ShortName("HotCherry".into()));
        // Re-serializar o parseado é estável (attrs crus preservados).
        let again = serialize_decrypted_message(&parsed).expect("ser2");
        assert_eq!(again, bytes);
    }

    #[test]
    fn sticker_externo_encaminhado_le() {
        // decryptedMessageMediaExternalDocument com thumb vazio e
        // atributo sticker (layer 23).
        let mut w = Writer(Vec::new());
        w.u32(0xfa95_b0dd);
        w.i64(999);
        w.i64(555);
        w.i32(1_700_000_000);
        w.string("application/x-tgsticker");
        w.i32(2048);
        w.u32(0x0e17_e23c); // photoSizeEmpty
        w.string("s");
        w.i32(2); // dc_id
        w.u32(TL_VECTOR);
        w.i32(1);
        w.u32(0x3a55_6302);
        w.string("😀");
        w.u32(0xffb6_2b95); // stickerset vazio
        let mut r = Reader {
            data: &w.0,
            offset: 0,
        };
        let media = read_media(&mut r).expect("media");
        assert!(media.is_sticker());
        assert_eq!(r.offset, w.0.len());
    }

    #[test]
    fn entidades_grouped_silent_preservados() {
        // entities: Vector<messageEntityBold offset0 len2>
        let mut ew = Writer(Vec::new());
        ew.u32(TL_VECTOR);
        ew.i32(1);
        ew.u32(0xbd61_0bc9);
        ew.i32(0);
        ew.i32(2);
        let mut msg = SecretTextExt::text(1, 0, "oi").reply_to(9);
        msg.entities_raw = Some(ew.0);
        msg.grouped_id = Some(4242);
        msg.silent = true;
        msg.no_webpage = true;
        let bytes = serialize_decrypted_message(&msg).expect("ser");
        let parsed = parse_decrypted_message(&bytes).expect("parse");
        assert_eq!(parsed, msg);
    }

    #[test]
    fn mensagem_antiga_layer45_le() {
        let mut w = Writer(Vec::new());
        w.u32(CTOR_MESSAGE_OLD);
        w.u32(1 << 3); // só reply
        w.i64(10);
        w.i32(0);
        w.string("antiga");
        w.i64(5);
        let parsed = parse_decrypted_message(&w.0).expect("parse");
        assert_eq!(parsed.reply_to_random_id, Some(5));
        assert!(!parsed.silent);
    }

    #[test]
    fn reacao_extensao_roundtrip_e_negociacao() {
        let reaction = SecretReaction {
            target_random_id: 12345,
            emoji: "❤️".into(),
            custom_emoji_id: 0,
            removed: false,
        };
        let bytes = serialize_reaction_service(888, &reaction);
        let (rid, parsed) = parse_reaction_service(&bytes)
            .expect("parse")
            .expect("é extensão");
        assert_eq!(rid, 888);
        assert_eq!(parsed, reaction);

        // Ação oficial (noop) não é extensão.
        let mut w = Writer(Vec::new());
        w.u32(CTOR_SERVICE);
        w.i64(1);
        w.u32(0xa82f_dd63);
        assert_eq!(parse_reaction_service(&w.0).expect("noop"), None);

        // Negociação: par oficial sem opt-in => fallback; remoção => nada.
        let oficial = ExtCapability::default();
        assert_eq!(
            reaction_route(oficial, &reaction),
            ReactionRoute::EmojiReplyFallback
        );
        let removida = SecretReaction {
            removed: true,
            emoji: String::new(),
            ..reaction.clone()
        };
        assert_eq!(
            reaction_route(oficial, &removida),
            ReactionRoute::Unsupported
        );
        let provado = ExtCapability {
            peer_sent_extension: true,
            user_enabled: false,
        };
        assert_eq!(reaction_route(provado, &removida), ReactionRoute::Extension);
        // Fallback é reply oficial de texto.
        let fb = reaction_fallback_message(999, 0, &reaction);
        assert_eq!(fb.text, "❤️");
        assert_eq!(fb.reply_to_random_id, Some(12345));
    }

    #[test]
    fn dados_truncados_e_lixo_recusam() {
        assert!(parse_decrypted_message(&[0x74, 0x46]).is_err());
        assert!(parse_decrypted_message(&[0; 32]).is_err());
        let mut msg = SecretTextExt::text(1, 0, "x");
        msg.media = Some(SecretMediaExt::Document {
            thumb: vec![],
            thumb_w: 0,
            thumb_h: 0,
            mime_type: "image/webp".into(),
            size: 1,
            key: vec![0; 32],
            iv: vec![0; 32],
            attrs: vec![DocAttr::Unknown { ctor: 0xdead_beef }],
            attrs_raw: None,
            caption: String::new(),
        });
        assert!(serialize_decrypted_message(&msg).is_err());
    }
}
