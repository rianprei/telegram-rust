# Audit Front C — feature survey vs other Telegram clients (2026-12-28)

Read-only audit. No code changed. Method: read `README.md`, verified claims in
`crates/core/src/{model,service,surface_*}.rs`, `crates/app/src/{main,surface_ui}.rs`,
`crates/calls`, `crates/callmedia` (grep for TL functions, commands, UI labels);
surveyed GitHub/web for: telegramdesktop/tdesktop, Telegram-iOS, DrKLO/Telegram
Android, Quill, Paper Plane / telegram-adwaita, plaingram, FinchGram, tgt,
ferogram, Numera (GPL reference only), Kotatogram, Nekogram, Nicegram,
Telegram X, Unigram, AyuGram, 64Gram (+ Nagram/OnRustGram/EdgeGram surfaced
in search as extra reference points).

Severity/value: **P0** = daily-driver blocker / core parity, **P1** = expected
in any full client, **P2** = power/Premium/monetization, **P3** = niche/cosmetic.
Effort: S ≤1d, M = days, L = 1–3wk, XL = >3wk (one dev, reusing existing engines).
Pure-Rust feasible: Yes / Yes* (needs new pure-Rust crate or own impl) /
Partial (platform/API-gated) / No (server/Premium/payment-gated, UI-only possible).

## Verified baseline (do NOT re-report as missing)

Confirmed in code, not just README: polls (vote/create multiple+quiz),
stories player (photo/WebM/MP4, progress/pause/seen), forum topics (list +
dedicated composer), scheduling + silent + list/delete scheduled, admin
19 rights / restrictions 23 fields / default banned rights / invite links
CRUD, reactions (quick menu, chips; custom-emoji reaction stored as
`custom:<id>`, paid reaction rendered ⭐), TGS + WebM-alpha stickers,
calls 1:1 + group audio/video/screencast/V2+V3/TURN/reflector, secret E2E
(DH/PFS/TTL/vault/fingerprint), mini-app engine (HTML/CSS/Boa/WebGL1+2/WASM
JIT+GC+threads/WebAudio/WS/SSE/Worker/IndexedDB/CloudStorage), folders
(read-only tabs), drafts (cloud draft read + local persist), presence/typing,
edit/delete/reply/quote-preview/forward/pin, global message search,
single-message translation (`messages.TranslateText`), privacy
(6 keys × all/contacts/nobody), sessions list/terminate, block/unblock,
channel comments read/post, inline bots, multi-account (separate session
files), light/dark + font scale 85–130%, desktop notifications (notify-send
toggle), read receipts, views, recent stickers, avatar photos, create
channel/supergroup/basic group, invite members, promote/remove.

**Central structural finding:** the exotic surface (mini-app engine, calls,
secret E2E) is far ahead of every Rust alternative, but the *ordinary*
message model is thin: `MessageItem` (`crates/core/src/model.rs`) carries only
`text + media_label + sticker + poll + web_app_buttons + reactions`. Every
other media kind collapses to a label (`[foto]`, `[documento]`, `[mídia]`)
with a download button (`media_label()` in `service.rs`). Most P0/P1 gaps
below are consequences of that one model decision, not of MTProto: the
bundled grammers 0.12 TL schema is modern (contains TodoList, StarGift,
monoforum, emoji_status, profile_color, proximity, bot_business, auctions…),
so nearly everything is UI/model work, not protocol work.

## Gap matrix

### A. Core messaging / media rendering (biggest gap)

| Feature | Where seen | Ours now (verified) | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Inline photos (thumb→full, viewer, zoom, save, copy) | all official, Quill, FinchGram, Paper Plane, plaingram | ❌ label + download to `.bin` only | P0 | M | Yes (image crate already in tree; story photo path reusable) |
| Inline video + player (seek, speed, fullscreen, PiP, streaming/progressive) | tdesktop/iOS/Android, Quill, Unigram, FinchGram (mpv) | ❌ label only; MP4/H.264+AAC decoder exists but only wired to stories/miniapp `<video>` | P0 | L | Yes (reuse rusty_h264/symphonia/story_mp4) |
| Voice messages: play (waveform, speed 1.5/2×, seek), record+send, trim | all official, Quill, tgt, Paper Plane (PipeWire Opus) | ❌ mic icon in composer is decorative (empty composer → send does nothing); no playback | P0 | M | Yes (Opus codec exists in callmedia; cpal exists) |
| Video messages (round notes): play + record | Android/iOS, Quill, tgt | ❌ label only | P1 | M | Yes (camera V4L2 + VP8/H.264 exist) |
| Audio/music messages + playlist player bar (next/prev, shuffle, loop, speed) | tdesktop, Unigram, FinchGram, tgt | ❌ label only | P1 | M | Yes (symphonia decode exists) |
| GIFs: inline autoplay + saved/search GIF picker | all official, Unigram | ❌ no GIF kind, no picker | P1 | M | Yes (WebM/MP4 path exists) |
| Albums / media groups (mosaic grid, grouped send, multi-attach) | all official, telegram-adwaita, OnRustGram | ❌ no `grouped_id`, single file by typed path only | P0 | M | Yes |
| Rich text entities render+compose (bold/italic/code/spoiler/quote/link/mention/hashtag/custom emoji, markdown shortcuts) | all official, Quill, FinchGram, Paper Plane | ❌ plain text only; entities dropped in model; spoiler/quote not rendered | P0 | M | Yes |
| Link previews (WebPage card, instant view, disable/enable preview on send) | all official, Quill, FinchGram | ❌ `[link]` label | P1 | M | Yes (fetch exists in miniapp; instant view = L) |
| Document cards (name/size/icon, preview txt/pdf/image, open-with, progress, pause/resume/cancel, downloads list) | tdesktop, Quill, FinchGram, telegram-adwaita | ⚠️ download only, saved as `{chat}-{msg}.bin`, no name/progress/cancel | P0 | M | Yes (pdf preview Yes*) |
| Drag&drop / paste image/file / file picker / screenshot annotate+send | tdesktop, Quill, FinchGram (annotator), Unigram | ❌ attach = type a filesystem path | P0 | S–M | Yes (egui/winit drop+clipboard; picker = own UI or portal) |
| Send options: compress vs file, caption editing, spoiler media, view-once/self-destruct media, send as voice/video note | Android/iOS/tdesktop | ❌ photo-vs-document by extension only, `spoiler:false` hardcoded | P1 | M | Yes |
| Message selection mode (multi-select, bulk forward/delete/copy, forward to multiple chats, forward without author/caption) | tdesktop, Kotatogram, 64Gram, Nicegram, Unigram | ❌ single-message actions only | P1 | M | Yes |
| History pagination / jump-to-date / jump-to-message / pinned-messages list / unread jump | all official, FinchGram | ⚠️ fixed 80-message history, no load-older (README states 80) | P0 | M | Yes |
| In-chat search (Ctrl+F, from-user, by media type, date) + search filters/tabs (chats/messages/media/links/files/voice) | tdesktop, Quill, FinchGram, 64Gram | ⚠️ global message search + local name filter only | P1 | M | Yes |
| Service messages rendered (joined/pinned/photo changed/title changed/group-call…) | all official | ❌ `[mensagem de serviço]` placeholder | P1 | S–M | Yes |
| Dice/games, contact cards, venue/location cards, invoice cards, story-mention cards rendered | Android/iOS/tdesktop | ❌ labels (`[dado]`, `[contato]`, `[local]`, `[fatura]`) | P2 | M | Yes |
| Checklists / to-do lists (create, toggle, add items, permissions) | official 2025 (Premium create), telegram-adwaita | ❌ no TodoList in model/UI (TL type exists in schema) | P2 | M | Yes (create Premium-gated server-side) |
| Message effects (full-screen emoji effects on send/receive) | Android/iOS | ❌ absent (comment in surface_schedule notes effect not sent) | P3 | M | Yes |
| Ephemeral/welcome messages, rich-text long posts (headings/tables/inline media, 2026) | official 2026 | ❌ absent | P3 | L | Yes |
| AI summaries / AI compose-rewrite / guest AI bots UI | official 2026, Nicegram AI | ❌ absent | P3 | M | Partial (server/Premium) |

### B. Chat list / chat management / profile

| Feature | Where seen | Ours now | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Archive (folder_id=1, archive settings, keep-archived, unread in archive) | all official, OnRustGram, Nullgram | ❌ icon exists, no archive action/list | P1 | S–M | Yes |
| Mute/unmute chat (durations, custom), pin/unpin chat, mark read/unread, delete chat, clear history, leave group/channel | all official, tgt | ❌ none in chat-row (click only, no context menu) | P0 | S–M | Yes |
| Folder CRUD (create/edit/reorder/delete, include/exclude rules, icons, share folder link, local folders) | tdesktop, Kotatogram (local), telegram-adwaita | ⚠️ read-only synced folders | P1 | M | Yes |
| Contacts list, add/edit/delete contact, contact sync, share contact, nearby people/groups | Android/iOS, Unigram, FinchGram | ❌ no contacts UI at all (only block/unblock + resolve @username) | P1 | M | Yes (nearby = geo API, Partial on desktop) |
| Own profile edit (name/bio/username/photo/video, birthday, personal channel, profile music, emoji status, colors) | all official | ❌ absent | P1 | M | Yes (Premium fields gated) |
| Peer profile / chat-info panel (bio, phone, username, members, shared media/links/files/voice tabs, common groups, admin list) | all official, FinchGram, telegram-adwaita, OnRustGram | ❌ header name only; admin member list exists in surface panel | P0 | M | Yes |
| Verified/scam/fake/restriction-reason badges, Premium badge, emoji status, profile colors, collectible username display | all official, 64Gram (restriction reason, chat ID) | ❌ model drops verified/scam/fake/premium/color/emoji_status | P1 | S–M | Yes |
| Animated profile pictures (play in list/chat) | Premium official | ❌ static photo only | P2 | M | Yes (video avatar via existing decoder) |
| Saved Messages UX (tags/reactions filter, forward-to-saved quick action) | Android/iOS, 64Gram | ⚠️ presumably reachable as a dialog; no tags/quick-save | P2 | S–M | Yes |
| Join via invite link / public link / tg:// + t.me deep-link routing, join-request approval queue, request-to-join | all official, telegram-adwaita, 64Gram (ban in join requests) | ❌ no link opening at all; invite links can be created but not consumed | P0 | M | Yes |
| QR login (show QR, scan-to-approve other devices) + QR share profile/chat | Android/iOS/Unigram/Quill/FinchGram | ❌ phone+code only | P1 | M | Yes* (QR encode/decode pure Rust) |
| Chat title/photo/description/username edit, discussion-group link, signatures, slow mode, auto-delete timer, available-reactions settings, anti-spam, join-to-send/request toggles, send-as | tdesktop/Android, FinchGram, 64Gram | ❌ create + members/admin/restrictions/invite only | P1 | M | Yes |
| Admin log / recent actions, channel/group statistics, member tags/titles in list | tdesktop, 64Gram, Guidegram | ❌ absent | P2 | M | Yes |
| Similar/recommended channels, channel auto-translation toggle, boosts UI (level, boost, giveaway create/participate) | Android/iOS/tdesktop | ❌ absent | P2 | M–L | Partial (boost/giveaway Premium/Stars) |
| Discussion group discovery (Discuss button) + comments polish (thread view) | tdesktop, Kotatogram | ⚠️ comments read/post via context menu; no linked-group discovery | P2 | S | Yes |

### C. Bots / payments / Premium / Stars / Business

| Feature | Where seen | Ours now | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Inline keyboards + callback buttons, reply keyboards, bot commands autocomplete, /start, bot menu/profile, attach-menu bots | all official, FinchGram, telegram-adwaita, tgt | ⚠️ only `web_app` buttons extracted; callback/url/switch-inline buttons dropped | P0 | M | Yes |
| Bot payments / invoices / Stars checkout, paid media unlock, paid reactions send, paid messages | Android/iOS, Numera (reference) | ⚠️ paid reaction displayed; no purchase/unlock flow | P2 | L | Partial (payment provider/Stars balance server-side) |
| Stars balance/history, gifts (send/receive/upgrade/resale/auction/collections/profile pinning), gift marketplace | official 2024–26, Numera | ❌ absent | P2 | XL | Partial |
| Premium UI (status, promo, limits awareness, custom emoji send/picker, infinite reactions, real-time chat translation, folder icons) | official Premium, AyuGram local-Premium cosmetics | ❌ no premium flag in model; custom emoji shown as `custom:<id>` text | P1 | M–L | Partial (entitlement server-side; rendering Yes) |
| Voice-to-text transcription (Premium API) | official Premium, Quill, Nekogram (free Workers AI), Nicegram, tgt hooks | ❌ absent; also blocked by no voice-message model | P1 | M | Yes (API) / Yes* (local whisper-style = XL) |
| Whole-chat / channel real-time translation, translation language picker, show-original toggle, translate selected/composer text | Premium official, Nekogram, AyuGram, 64Gram, Nicegram | ⚠️ single message → fixed target, no language choice/original toggle | P1 | M | Yes |
| Business: quick replies, greeting/away messages, opening hours, location, business links, chatbot connection, business mode | official Business, Nicegram quick replies | ❌ absent (TL present) | P2 | L | Partial (Premium Business) |
| Suggested posts + channel direct messages (monoforum, paid DM price) | official 2025 | ❌ absent | P2 | L | Partial (Stars/TON payment) |
| TON wallet UI / collectible usernames / Fragment numbers | Android/iOS, Unigram (Grams/TON Connect) | ❌ absent (wallet icon only) | P3 | XL | Partial/No (custody, compliance; display-only Yes) |
| Web-apps catalog / bot discovery, mini-app attachment menu | Android/iOS | ⚠️ open from bot menu/button only; no catalog/attach menu | P3 | M | Yes |

### D. Stories / calls extras

| Feature | Where seen | Ours now | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Post/edit/delete stories, story editor (text/stickers/links/music), privacy lists, close friends | Android/iOS/tdesktop | ❌ view-only | P1 | L | Yes (editor XL) |
| Story reactions, replies, views list, viewers, albums/highlights, pinned stories, live stories | Android/iOS | ⚠️ view count parsed; no react/reply/views-list/albums/live | P2 | M–L | Yes |
| Fullscreen story viewer polish (hold-pause, swipe, mute, speed) | Android/iOS | ⚠️ player exists in panel; not fullscreen-first | P3 | S | Yes |
| Group-call invite links, scheduled video chats, title, recording, RTMP livestream, raise-hand UI, participant volume/mute-others, join-as | Android/iOS/tdesktop | ⚠️ join/create/start-scheduled + mute-self + raise-hand TL hint; no invite link/record/RTMP/volume UI | P2 | M–L | Yes |
| Call recording, noise suppression/voice enhance toggle, screen-share source picker (window vs screen), camera switch, PiP call window | Nicegram (record), Nagram (noise suppress), tdesktop | ⚠️ AEC module exists; no user toggles/picker/recording/PiP | P2 | M | Yes (Wayland portal Partial) |
| Call log / missed-call list | Android/iOS, Nullgram | ❌ absent | P3 | S | Yes |

### E. Privacy / security / account / data

| Feature | Where seen | Ours now | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Ghost mode (no read receipts/typing/online/story-view, per-chat, mark-read-after-reply) | AyuGram, Nicegram, Nagram/EdgeGram, OnRustGram | ❌ read-on-open always; typing always sent | P1 | S–M | Yes (client-side suppression) |
| Anti-delete / anti-recall + edit history (local vault, deleted-media pre-download, search/export diary) | AyuGram, 64Gram lineage, EdgeGram, OnRustGram | ❌ deletions/edits applied destructively | P1 | M | Yes (encrypted local store; secret vault pattern reusable) |
| Regex/shadow-ban local filters, hide blocked/sponsored/Premium upsells, streamer mode | AyuGram, 64Gram, OnRustGram | ❌ absent (sponsored messages not fetched either — see below) | P2 | S–M | Yes |
| Local passcode lock + biometric unlock + session encryption at rest | tdesktop, Android/iOS, OnRustGram (ChaCha20-Poly1305) | ❌ session.json plaintext (0600); secret vault encrypted but main session not | P1 | M | Yes (desktop biometric Partial) |
| Proxy UI (SOCKS5/HTTP/MTProxy, ping, per-account, share link) | tdesktop, Nekogram/NekoX, telegram-adwaita, ferogram (MTProxy transport) | ❌ no proxy support in UI/transport config | P1 | M–L | Yes |
| Two-step verification management (set/change/remove, recovery email, hint), account self-destruct timer, delete account, passkeys | Android/iOS/tdesktop | ⚠️ 2FA password entry at login only | P1 | M | Yes (passkeys Partial) |
| Privacy exceptions (allow/disallow specific users), last-seen exact, phone-number discoverability, voice-message privacy, birthday privacy, gifts privacy, sensitive-content toggle, age verification | Android/iOS | ⚠️ 6 keys × 3 coarse levels, no exceptions/newer keys | P2 | M | Yes |
| Report message/chat/user flow, copyright complaint, restriction appeal | all official | ❌ absent | P2 | S–M | Yes |
| Sponsored messages render + hide/report (and Premium no-ads awareness) | Android/iOS/tdesktop | ❌ not fetched (absence = ad-free, but channel-owner parity/reporting missing) | P3 | S | Yes |
| Export Telegram data (HTML/JSON, per-chat, media caps, pause/resume) | tdesktop exclusive, Numera secret export (reference) | ❌ absent | P1 | L | Yes |
| Import chat history (WhatsApp etc.), import contacts | Android/iOS | ❌ absent | P3 | L | Yes |
| Data & storage (usage by chat/type, cache caps/auto-clear, auto-download rules per chat type/network, download/upload speed limits/boost, downloads manager) | tdesktop/Android/iOS, 64Gram/Kotatogram speed boost, telegram-adwaita | ❌ caches exist (avatars/stickers/stories) with no accounting/caps/UI | P1 | M | Yes |
| Sessions polish (device/IP/location, rename, terminate-all-others, login alerts) | Android/iOS, OnRustGram | ⚠️ list + terminate exists; detail depth unverified in UI | P3 | S | Yes |

### F. Appearance / settings / notifications / platform

| Feature | Where seen | Ours now | Sev | Effort | Pure-Rust? |
|---|---|---|---|---|---|
| Settings surface overall (account, notifications, privacy, data, appearance, language, advanced) | all official, telegram-adwaita full preferences | ⚠️ settings = theme + font scale + notify toggle + shortcuts list | P1 | M | Yes |
| Themes: accent colors, chat themes/wallpapers (per-chat, both-sides Premium, blur/pattern), bubble radius, custom theme import | Android/iOS/Unigram/64Gram | ⚠️ light/dark + drawn wallpaper only | P2 | M | Yes |
| Night-mode auto schedule / system theme sync, interface scale (≠font), font family/monospace, animations toggle, large emoji, sticker size, emoji set (Apple/Google/MS/Twitter/system), send-by-Enter toggle, spellcheck, emoji auto-replace/text replaces, language packs/UI localization | tdesktop, Kotatogram, Nekogram, Unigram, AyuGram | ⚠️ font scale only; UI strings hardcoded PT-BR; Enter always sends | P2 | M (localization L) | Yes (spellcheck Yes*) |
| Notifications rich (per-chat sound/mute, mention/reaction alerts, preview privacy, badge count, tray icon/minimize-to-tray, quick reply/mark-read actions, Do Not Disturb schedule) | tdesktop, Unigram, telegram-adwaita | ⚠️ notify-send on/off, no tray/actions/sounds/per-chat | P1 | M | Partial (Linux DE variance; D-Bus Yes*) |
| Keyboard: command palette / quick switcher with contacts+public search, in-chat search, new-window chat, multi-window | plaingram (Cmd-K), FinchGram, tgt, 64Gram/Yurigram | ⚠️ Ctrl+K = search field; global search is messages-only, no public people/channels, no phone search | P1 | M | Yes |
| Impersonation/scam name flagging (mixed-script/unicode), show chat/message IDs, copy callback data, admin titles | plaingram, 64Gram | ❌ absent | P3 | S | Yes |
| Location: send location/venue, live location + proximity alerts, map preview | Android/iOS, Unigram | ❌ label only | P2 | M | Partial (map tiles = external service; static preview Yes) |
| Sticker/emoji packs: browse/install/remove packs, favorites, trending, custom-emoji packs, sticker maker | all official | ⚠️ recent stickers only | P1 | M | Yes |
| Scheduled reminders (remind-me via Saved Messages), silent/scheduled polish, repeat scheduled | Android/iOS | ⚠️ schedule+silent exists; no reminder shortcut | P3 | S | Yes |

## What competitors lack that ours already has (context, not gaps)

Quill/Paper Plane/FinchGram/plaingram/tgt all ride TDLib (C++) and still lack
secret chats (Quill/plaingram partial), a pure-Rust mini-app engine, or both.
ferogram is a library (TgCalls wraps native stack). Numera is an MCP server,
not a client (GPL — reference only, do not copy). AyuGram/64Gram/Kotatogram
inherit tdesktop's full surface but are C++/Qt forks; their *differentiators*
(ghost, anti-delete, filters, streamer, local Premium cosmetics, speed boost,
multi-forward) are exactly the cheap pure-Rust wins in §E/§A above.
Nekogram/Nicegram differentiators worth copying: free transcription route,
whole-chat translation, quick replies, forward-as-copy, private reply,
double-bottom passcode. Telegram X: gesture/bubble/peek-preview UX only.

## Recommended order (value ÷ effort, pure-Rust)

1. **Message model v2 + media rendering** (entities, photo/video/voice/audio/
   GIF/album/document cards, link preview, service messages) — unlocks ~15 rows.
2. **Chat-list actions + chat-info/profile panel + deep-link/invite joining**
   (mute/pin/archive/mark-unread/delete/leave, badges, shared media).
3. **Composer**: file picker/drag-drop/paste, multi-attach album, caption/
   spoiler/compress options, emoji+GIF+sticker-pack picker, bot keyboards/
   commands, voice record.
4. **History pagination + in-chat search + multi-select.**
5. **Ghost mode + anti-delete/edit-history vault + regex filters** (AyuGram
   parity, small, differentiating, no server dependency).
6. **Account/settings**: profile edit, folder CRUD, contacts, QR login,
   proxy, passcode+session encryption, 2FA management, storage/auto-download,
   notifications/tray, appearance options, localization scaffold.
7. **Premium/transcription/translation polish**: premium flag+badges, custom
   emoji render/send, emoji status/colors, animated avatars, voice-to-text,
   whole-chat translation.
8. **Stories post/react, checklists, business, stars/gifts/paid media,
   suggested posts/monoforum, boosts/giveaways, export/import** (L/XL,
   several payment/Premium-gated — render-first, transact later).

## Sources (surveyed 2026-12-28)

- AyuGram: https://github.com/AyuGram/AyuGramDesktop
- OnRustGram (extra): https://github.com/HanoiClown/OnRustGram
- Nekogram: https://github.com/Nekogram/Nekogram
- Nicegram: https://apps.apple.com/np/app/nicegram-dual-telegram-x-ai/id1608870673?platform=ipad
- Nagram/NekoX: https://github.com/NextAlone/Nagram
- Quill: https://github.com/shinycake/quill
- plaingram: https://github.com/n13/plaingram
- FinchGram: https://myslop.shop/a/finchgram
- ferogram: https://github.com/ankit-chaubey/ferogram
- Paper Plane: https://github.com/paper-plane-developers/paper-plane
- telegram-adwaita: https://github.com/mrcook1e-ai/telegram-adwaita
- tgt: https://github.com/FedericoBruzzone/tgt/pull/258
- Kotatogram: https://github.com/kotatogram/kotatogram-desktop/releases
- 64Gram: https://github.com/TDesktop-x64/tdesktop/releases/tag/v1.2.16
- Unigram: https://github.com/UnigramDev/Unigram/releases
- Numera (GPL reference only): https://github.com/KiaroSama/Numera-Telegram-mcp
- Telegram Premium API: https://core.telegram.org/api/premium
- Telegram 2025–26 features: https://telegramchannels.io/articles/whats-new-in-telegram-updates
