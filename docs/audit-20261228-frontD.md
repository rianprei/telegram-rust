# AUDIT FRONT D — UI code inventory vs UI-FIDELITY-SPEC (2026-12-28, read-only)

Scope: `crates/app/src/` vs `docs/UI-FIDELITY-SPEC.md`. No code changed.
Line refs are as of this audit. Severity: **H** = visible on main screens,
**M** = visible on secondary/stock-widget surfaces, **L** = token/doc drift.

## 1. Inventory

### 1.1 `crates/app/src/` (20,626 lines, 12 files)

| File | Lines | Role |
|---|---:|---|
| `main.rs` | 5,658 | App state, demo data, login, chat list, conversation, composer, bubbles, modals, CLI/`--screenshot` |
| `sticker_tgs.rs` | 2,803 | TGS/Lottie parser+raster (not UI chrome) |
| `call_media.rs` | 2,254 | Call media engine (not UI chrome) |
| `surface_ui.rs` | 2,208 | "Mais recursos" window: polls/inline/topics/stories/privacy/admin/schedule/accounts |
| `miniapp_ui.rs` | 2,147 | Mini-app host chrome + DOM paint/input |
| `sticker_webm.rs` | 1,510 | WebM/VP9 sticker decode |
| `icons.rs` | 1,178 | 63 hand-drawn vector icons (24×24 view-box) + `icon_button` |
| `theme.rs` | 958 | Palette (dark+light), metrics/anim consts, fonts, wallpaper, ripple, veil, menu item, `apply()` |
| `call_ui.rs` | 852 | Call screens/banners/controls |
| `runner.rs` | 669 | Own egui+glow+winit integration (no eframe), screenshot readback |
| `sticker_player.rs` | 326 | Animated-sticker texture cache |
| `story_mp4.rs` | 63 | Story MP4 glue |

UI-chrome proper ≈ main+surface+miniapp+call_ui+theme+icons = **12,711 lines**.
Assets: `crates/app/assets/fonts/` OpenSans Regular/SemiBold/Bold/Italic +
NotoEmoji + emoji-icon-font (OFL/MIT noted); demo sticker fixtures `.tgs/.webm`.

### 1.2 egui version / stack

- `egui`/`egui-winit`/`egui_glow` **0.33** declared (`crates/app/Cargo.toml`),
  resolved **0.33.3** in `Cargo.lock`; `glow 0.16`, `glutin 0.32`, `winit 0.30`.
- `default-features=false` (no `default_fonts`: Open Sans embedded instead,
  `theme.rs:326-405`); own runner, no eframe/`links`.
- Custom-drawn (Telegram look): chat/secret rows, folder rail, bubbles,
  avatar gradient, wallpaper, ripple, menu items, icon buttons, badges,
  reaction chips, web-app buttons, modal veil/frame.
- Stock egui widgets still used (see §5): `ui.button` ×54, `Button::new` ×15,
  `TextEdit` ×30, `ui.checkbox` ×5 (+1 in settings), `Slider` ×1,
  `selectable_label` ×4 (+quick reactions), `DragValue` ×2, `small_button`,
  `menu_button` ×3, `context_menu` ×2, `Window::new` ×7, `ScrollArea` ×9,
  `ui.separator` ×21, `ui.spinner` (login), tooltips via `on_hover_text`.
  No `ComboBox`, no radio, no `ProgressBar`, no toggle switch anywhere.

### 1.3 Tests (static count; `cargo test --list` not run — would rebuild workspace)

`#[test]` (+1 `#[tokio::test]` in core) per crate:

| Crate | Files | Lines | Tests |
|---|---:|---:|---:|
| core | 14 | 20,179 | 85 |
| miniapp | 40 | 100,660 | 318 |
| calls | 10 | 7,983 | 33 |
| callmedia | 19 | 11,625 | 66 |
| app | 12 | 20,626 | 36 |
| android-app | 3 | 2,921 | 6 |
| **Total** | | | **544** |

⚠ README claims "598 testes" (`README.md:306`) and `docs/CRANELIFT-AUDIT.md:704`
says 583 — neither matches the 544 static `#[test]` count (parameterized/
generated cases may explain part; unverified). App-crate UI tests are only
in `theme.rs` (5: peer-color map, avatar gradient, font TTF, ripple tokens)
+ sticker/call tests; **no layout/screenshot regression test**.

### 1.4 TODO/FIXME/stub scan

- **Zero** `TODO`/`FIXME`/`XXX`/`HACK`/`todo!()`/`unimplemented!()` in
  `crates/app/src/*.rs`. "placeholder" hits are the palette token / HTML
  attr only. Clean.
- But `#[allow(dead_code)]` hides unused spec surface: `Palette` struct
  (`theme.rs:16`), `metrics` (`:290`), `anim` (`:311`), `italic()` (`:405`),
  `menu_frame()` (`:700`), `Icon` enum/ALL/`icon_button_glyph`/`label`
  (`icons.rs:33,100,331,355`). Unused metrics: `ROW_AVATAR`, `TOP_BAR`,
  `BUBBLE_RADIUS`, `COMPOSER`, `COMPOSER_BUTTON`, `BADGE_HEIGHT` have **0**
  call sites — values are re-hardcoded at use sites (drift risk, §3).
- Declared-in-UI limitations (honest, but fidelity gaps): attach = type a
  filesystem path (`main.rs:4715-4722`, no file picker); stickers panel =
  recents only, no emoji/GIF panel; mini-app clipboard read not delivered
  to page (`main.rs:3323-3337` status text); surface window demo banner.

## 2. What already matches spec (verified in code)

- **Palette core is spec-exact** both themes (`theme.rs:73-224`): windowBg
  `#17212b/#fff`, dialogsBgOver `#202b36/#f1f1f1`, dialogsBgActive
  `#2b5278/#419fd9`, msgIn `#182533/#fff`, msgOut `#2b5278/#effdde`,
  accent `windowBgActive #5288c1/#40a7e3`, accent_text `#6ab3f3/#168acd`,
  badge `#4082bc/#40a7e3`, badge_muted `#3e546a/#bbb`, online
  `#63b6ff/#4dc920`, draft `#ff525d/#dd4b39`, danger=attention
  `#ec3942/#d14e4e`, search_bg=filterInputInactive `#242f3d/#f1f1f1`,
  menu/box/sidebar (incl. light sidebar `#293a4c`), pinned, reply bars,
  msg dates, checks, link in/out, peer name/avatar 1–8 + official
  `PeerColorIndex` map (`theme.rs:407-440`), ripple tokens, `layerBg #0000007f`.
  Spec §5's old divergences (accent `#2aabee`, text `#fff`, hover `#202c3a`,
  selected `#4198d6`, danger `#e17076`) are **fixed in code** — but README
  still says accent `#2aabee` (`README.md:13`, L).
- **Metrics used**: list 260–540, ratio 5/14 (`main.rs:3296-3302`), folder
  rail 72 / button 62 (`:3286,3361`), row 62 (`:5132`), avatar 46 (`:5163`),
  top avatar 42 (`:4443`), bubble max 430 / min clamp 160 (`:5259`),
  bubble padding (11,8) + radius 6 with square tail corner (`:5051-5065`),
  composer buttons 46 (`:4739,4745,4796`), search height 35 (`:3495`),
  menu item h34/icon24/text@48/min-w180, separator 11px/1px (`theme.rs:730-790`),
  modal radius 3, menu radius 6, box shadow, veil fade 200ms.
- **Type**: Open Sans embedded; Body/Button 13, Small 12, Heading semibold 17
  (`theme.rs:853-862`); name semibold 13, badge bold 12, folder 11 semibold.
- **Anim**: `animation_time=120ms` micro; ripple expand 650 ease-out-cubic +
  fade 200 (`theme.rs:583-643`); conversation fade 200 (`main.rs:4424-4430`);
  typing dots ~400ms/dot (`:4853-4865`).

## 3. Divergences spec-vs-code

### 3.1 Palette / color usage

| # | Sev | Spec | Code |
|---|---|---|---|
| D1 | M | `msgServiceBg #213040d5 / #517c417f` (alpha, wallpaper-adjusted) | opaque `#213040` dark, invented opaque `#8aa88f` light (`theme.rs:134,197`); only used for empty-chat pill (`main.rs:4408`), **no date/service pills in history at all** |
| D2 | M | call tokens `callBg #14191ff5`, answer `#488fc9/#64c15b`, hangup `#cc4646/#d75a5a`, bar `#366693/#419fd9` | palette has them (`theme.rs:131-133,194-196`, alpha dropped) but `call_ui.rs` hardcodes brand `#2aabee` ×3 (`:647,666,688`), green `#0ac04e` (`:631,733`), red `#e13a3a` (`:621,707`), `#2b3a4a`, flat light-palette avatar colors theme-independent (`:270-276`), panel `#17212b` even in light (`:377,523`) |
| D3 | M | secret-chat green not in spec | hardcoded `#0ac04e` ×3 (`main.rs:3711,4934`, `call_ui.rs:246,294` speaking ring) — same in both themes, no token |
| D4 | L | `dialogsNameFg #f5f5f5/#222222` | row/top name uses `p.text` = `#f5f5f5/#000000` (`main.rs:5180,4452`); `p.bold` (`#e9e8e8/#222`) defined, ~unused for names |
| D5 | M | selected row: preview/date/service all `#ffffff`, only draft `#a9caf0/#c6e1f7` | all secondary text = `selected_muted()` = draft color (`theme.rs:232-238`, `main.rs:5151-5155`); date in selected row also not white |
| D6 | M | `dialogsDateFg #8696a8/#999`, 13px | date 12px, and **accent_text when unread** (`main.rs:5193-5200`) — official keeps date gray, badge carries unread |
| D7 | L | `chip` n/a; reaction chosen ≈ `msgInBgSelected #2e70a5/#c2dcf2` | `chip_chosen #2b5278/#d6ebfa`, `chip #202b36/#f1f1f1` (`theme.rs:98-99,161-162`) |
| D8 | M | search active: bg `#242f3d/#ffffff`, border `#242f3d/#54c3f3`, radius 18, margins (12,8,30,5) | stock `TextEdit`, margin (30,8,8,5) for icon, radius = widget 6, bg always `extreme_bg_color=search_bg`, focus border = egui default stroke (`main.rs:3495-3514`, `theme.rs:807`) |
| D9 | L | `placeholderFgActive #4f5b67/#aaaaaa`, `activeLineFg`, `inputBorderFg` | no tokens; egui hint color = weak text, no active line (all inputs) |
| D10 | M | group-call banner = `callBarBg` | fill `p.accent` (`main.rs:4538`); web-app button fill `p.accent` radius 10 (bot-kb spec: h36, radius 6, translucent) (`main.rs:5478-5498`) |
| D11 | L | `historyScrollBarBg #7f84897a/#517c417a` etc., scroll w12 r3 in history, w10 r2 elsewhere, thumb min 20, fade 150/hide 1000 | only `bar_width=10`, `handle_min_length=20` set (`theme.rs:847-851`); bar colors = stock egui Visuals defaults (not set), same width in history, egui overlay/floating behavior ≠ tdesktop |
| D12 | L | tooltip `#16222d/#d4e0ea` dark, `#eef2f5/#5d6c80` light | not set → stock egui tooltip (window_fill alpha244 + default text) |

Missing palette tokens (spec §1, absent from `Palette`): hover-text variants
(`windowFgOver`, `dialogs*Over` except bg), `msgIn/OutBgSelected`,
`msgSelectOverlay`, mono fg, file-circle/waveform colors, `emojiPan*`,
`botKbBg`, `sliderBg*`, `checkboxFg`, `activeButtonBgRipple`,
`lightButtonBg/Ripple`, `mainMenuCoverBg/CloudBg`, `titleBg*`,
`scrollBarBg*`, `historyToDown*`, `msgFile1..4Bg`, call bar/muted.
Consequence: those surfaces fall back to stock egui or nearest token.

### 3.2 Metrics / layout

| # | Sev | Spec | Code |
|---|---|---|---|
| D13 | H | window 800×600, min 380×480; adaptive wide 880; 3rd column 292–392; small column 66 | 1180×760, min 360×560 (`main.rs:92-93`); narrow breakpoint 720 (`:3280,3529`); **no profile 3rd column, no avatar-only small column** |
| D14 | M | list ratio of body width | ratio of full content width incl. 72px rail (`main.rs:3301`); list is egui `SidePanel::resizable` → stock drag separator line/handle visible between columns |
| D15 | H | top bar h54, avatar 42 in 54×54 button, search/phone 40×54 glyph≈18, menu 44×54 | header = `Frame`+horizontal, height from content (~42+spacing, no 54, no inner margin) (`main.rs:4433-4528`); actions are 40×40 icon buttons; **no search-in-chat, no ⋮ menu**; extra non-official buttons: "🛍️ Mini app" stock button, lock icon |
| D16 | M | row padding (10,8,10,8), name x68 top10, preview top34 | inset shrink(8,6) → name x64, vertically centered pair (`main.rs:5157-5166`); truncation by char count 26/38 (`:5178,5220`) not by pixel width/ellipsis; item_spacing (8,6) adds gaps |
| D17 | H | row: verified star, group/channel/bot glyph, sent checks/clock, mention badge, muted badge gray, archive row | none rendered in `chat_row` (`main.rs:5123-5250`): pin glyph only; badge always `p.badge` (muted state not shown), badge h≈19 via margin(5,1)+12bold ✓ but radius 10 (pill ✓); secret row badge 11px strong, margin(6,1) (`:5045-5057`) |
| D18 | M | folder button: icon top6, label top40, badge h17 font12 semibold stroke2 | icon center−11, label center+15, badge 20×17 radius9 font **11** semibold, no stroke, fill `sidebar_text_active` not `sideBarBadgeBg #5eb5f7` (close) (`main.rs:3378-3416`); all folders use `Icon::Archive`, "Todas" uses hamburger (official: folder icons / all-chats icon) |
| D19 | H | bubble margin (16,6,56,2), grouped top 0, tail shape, avatar ⌀33 in groups, shadow 2 `msgIn/OutShadow`, time inline bottom-right with 24px check space, date pill, unread bar h32, to-down 52×62 after 480px | uniform `add_space(4)` between all bubbles, no grouping/tail/avatar/date-pill/unread-bar/to-down (`main.rs:4838-4850`); width est. `chars*7.6+24` clamp 110..max−20 (`:5068-5070`) vs real text measure; meta row always own line right-aligned, time 11px (spec token 13), views as bare number (no eye icon), "editada/fixada" text prefixes; shadow black alpha 26 light / 0 dark (spec light out `#3ac34740`, in `#748ea229`) (`:5060-5065`); sticker 150×scale clamp 96–210 (spec 228–256) (`:5334`) |
| D20 | M | composer bar h46, field min36 max224, placeholder margins (7,5,7,5), order emoji·field·attach·mic/send, glyph 24 in 46 | panel inner_margin 8 all round + stock multiline TextEdit (own bg `search_bg`, radius 6, frame) → bar taller, field looks like boxed input not flat compose area; order attach·emoji·field·send (`main.rs:4738-4805`); icon glyph = 46−2×(46×0.19)≈28.5 (`icons.rs:396`) vs 24; mic click **sends** (empty composer) instead of voice record (`main.rs:4790-4804`); no schedule/silent/bot-keyboard buttons |
| D21 | M | reply/edit bar h49, icon @(13,13), cancel 49×49 ripple40; pinned bar `historyPinnedBg` ~49 | inline rows inside composer panel, icon 20, stock `small_button("✕")`, separator (`main.rs:4608-4670`); pinned margin (12,5), title 11 strong + preview 12 (spec 13/13), no close/jump click (`:4568-4595`) |
| D22 | M | main menu drawer w274, cover 134, avatar 48@(24,20), item padding (76,13,28,13) | hamburger is stock `menu_button` with 3-space label + icon painted over (`main.rs:3421,3493`), popup menu (not drawer), no cover/avatar; contains stock TextEdit for @usuario (`:3465-3469`) |
| D23 | M | modal w320/364, title h56 @(23,20) 17 semibold, button h36 14 semibold, radius 3 | `Window::new` + modal_frame margin (22,18); title = egui window title bar (stock, draggable, ✕), width auto (settings) / 520 (surface, `surface_ui.rs:470-473`), buttons stock h≈27 (`button_padding 12,7`) 13px; forward rows h48 avatar40 (official-ish 62/46 in list) (`main.rs:4286-4318`) |
| D24 | L | menu w180–300, item padding (17,8,17,7) ⇒ h≈34 | menu_item h34 ✓ but width = available (≥180, unbounded — context menu can exceed 300), text@48 ✓, icon center x24 (spec canvas at ~17+12) (`theme.rs:751-790`) |
| D25 | L | login: (not in spec; official intro) | centered 96px accent circle + Send glyph, title 28 strong, form w340, inputs stock boxed, primary button h40 radius3 semibold14 fill button_bg ✓-ish (`main.rs:3066-3270`); spinner stock egui |
| D26 | M | font scale = interface scale 75–300% + user font size | zoom 85–130% only, step 5% (`theme.rs:866`, `main.rs:4192`); sticker sizes double-scale (zoom × font_scale, `main.rs:4683,5334`) |

### 3.3 Typography in practice

- `.size(12.0)` ×38 and `.size(11.0)` ×10 dominate over 13 (×18+semibold):
  secondary text systematically 1–2px smaller than spec 13 (status, preview
  meta, pinned, reply, surface labels). `.size(12.5)` ×7 (secret preview,
  reactions) has no spec counterpart.
- `.strong()` ×42 (main 19, surface 18, call 3, miniapp 2): egui strong =
  same Proportional family with stronger color/weight emulation, **not**
  Open Sans SemiBold — headings/labels that should be semibold render
  regular-weight. Only explicit `theme::semibold()` (×13) is true semibold.
- Monospace family = Open Sans proportional pushed in (`theme.rs:365-369`):
  code/mono text not monospaced. Italic family registered, `italic()` unused.
- Emoji: Noto Emoji monochrome + icon font; variation selector stripped
  (`main.rs:5635-5638`) → color emoji in messages render mono, unlike official.

### 3.4 Animation / interaction

- Present: ripple 650/200, veil/modal fade 200, conversation fade 200
  (but starts at opacity 0.25, `main.rs:4430`; spec slide 240/shift100 in
  1-col not implemented — narrow switch is instant cut), micro 120 via
  egui `animation_time` (widget hover/active color lerp — official hover
  is instant; egui also animates scroll? no).
- Absent: menu open 200/close 150 scale+fade (egui popup instant),
  slide 240, folder slide 200, online-badge 150, to-down 150,
  placeholder 100, poll fill 300, highlight fade 500/3000 (highlight =
  static accent stroke 1.5, `main.rs:5045-5049`), shake 300, scrollbar
  fade/hide, message send/receive animation, typing in list uses same
  dots label (official: "typing" text in accent, ok-ish).
- Hover: custom rows/rail/menu/icon-buttons paint hover instantly ✓;
  press: ripple only, no pressed bg except menu_item/icon_button
  (`theme.rs:756,381`); chat row press = ripple over hover bg.
  Cursor: PointingHand only on icon_button/menu_item (`icons.rs:393`,
  `theme.rs:773`) — chat rows, folder rail, chips, forward rows keep
  default arrow. Tooltips: stock egui, only 11 `on_hover_text` sites.
- Scroll: 9 `ScrollArea`s, all default config except history/secret
  `stick_to_bottom(true)`; no `scroll_bar_visibility` tuning, no kinetic/
  smooth config, chat list & surface & forward show stock egui scrollbar
  (floating overlay, default colors — see D11); horizontal folder tabs
  (narrow) = stock selectable_labels + horizontal scrollbar.

## 4. Demo views & screenshot tooling

`TG_DEMO_VIEW` values (`main.rs:744-773`; help text `:128` lists only
call|secret|chat|light|modal|forward — **surface & menu undocumented there**):

| Value | Opens |
|---|---|
| *(unset/other)* | mini-app demo (default) |
| `secret` | secret chat (selected_secret preset) |
| `call` | fake group call (`call_ui::demo_call`) |
| `surface` | "Mais recursos" window |
| `chat` | conversation (dark) |
| `light` | conversation, light theme |
| `modal` | Settings modal over conversation |
| `menu` | fake context menu centered (`ui_demo_menu`, `main.rs:4364-4400`) |
| `forward` | "Encaminhar para…" modal |

Screenshot: `--screenshot <png>` implies demo; after 1600ms sends
`ViewportCommand::Screenshot`, runner reads framebuffer (`runner.rs:353-369`),
`maybe_screenshot` saves PNG via `image` crate and closes (`main.rs:2964-2992`).
Window fixed 1180×760 for shots. No headless/offscreen mode — needs a real
GL window (Wayland/X11), so CI shots need a compositor/Xvfb+GL.

Exact commands (from repo root; binary must be built first):

```bash
cargo build --release -p telegram-rust
TG_DEMO_VIEW=chat    ./target/release/telegram-rust --screenshot dist/fidelity/after-chat.png
TG_DEMO_VIEW=light   ./target/release/telegram-rust --screenshot dist/fidelity/after-light.png
TG_DEMO_VIEW=secret  ./target/release/telegram-rust --screenshot dist/fidelity/after-secret.png
TG_DEMO_VIEW=call    ./target/release/telegram-rust --screenshot dist/fidelity/after-call.png
TG_DEMO_VIEW=modal   ./target/release/telegram-rust --screenshot dist/fidelity/ui8-after-modal.png
TG_DEMO_VIEW=forward ./target/release/telegram-rust --screenshot dist/fidelity/ui8-after-forward.png
TG_DEMO_VIEW=menu    ./target/release/telegram-rust --screenshot dist/fidelity/ui8-after-menu.png
TG_DEMO_VIEW=surface ./target/release/telegram-rust --screenshot dist/screenshot-surface.png
./target/release/telegram-rust --screenshot dist/screenshot-miniapp-motor.png   # default = miniapp
./target/release/telegram-rust --demo                                            # interactive demo
```

`dist/fidelity/` holds before/after pairs (2026-12-25): `before-{layout,secret,surface}.png`,
`after-{call,chat,light,secret}.png`, `ui8-{before-chat,after-{chat,forward,light,menu,modal}}.png`.
No script generates them — manual env+flag invocations above (inferred from
filenames/code; no Makefile/justfile/script in repo root or packaging/).

## 5. Stock-egui leak map (where it doesn't look like Telegram)

`theme::apply` (`theme.rs:795-867`) sets: panel/window fill, extreme/faint bg,
widget bg/fg/corner for noninteractive/inactive/hovered/active/open,
selection, hyperlink, window/menu radius+shadow, spacing, text styles.
**Not set** (stock egui 0.33 defaults leak): `widgets.*.bg_stroke` (button/
input borders), `widgets.*.expansion`, `text_cursor`, `warn_fg_color`/
`error_fg_color`, `code_bg_color`, scroll bar colors (derived from widget
visuals), `indent_has_left_vline`, `striped`, `slider_trailing_fill`,
`handle_shape`, `collapsing_header_frame`, `button_frame` defaults per widget.

| Widget | Sites | Leak |
|---|---|---|
| Buttons `ui.button`/`Button::new` | 54+15, esp. `surface_ui.rs` (whole window), modals OK/Cancel (`main.rs:2644-2672,3855-4244`), poll options in bubble (`:5395`), media "[foto] baixar" (`:5365`), miniapp header Fechar/←/⚙ (`miniapp_ui.rs:880-900`), call controls are text glyphs "mic/cam/X/✕" in circles (`call_ui.rs:619-762`) | transparent inactive bg + hover fill radius6 + padding(12,7) = flat egui pill; official = lightButton (accent text, hover tint, radius3, h36) or activeButton. Poll/media buttons inside bubble look like form buttons, not bot-kb rows |
| TextEdit | 30: login, search, composer, attach path, all surface forms, miniapp inputs (`miniapp_ui.rs:1795`) | boxed field, `extreme_bg_color` fill, stock border+focus stroke, stock cursor/selection; official = flat area + bottom active line (login/search/composer) |
| Checkbox | settings notifications (`main.rs:4205`), surface ×5 (`surface_ui.rs:537-538,1646,1885,2096`) | egui square+check, `checkboxFg` token unused; official = round toggle/check in boxes. **No toggle switch** for theme/notifications (selectable_label pair + checkbox) |
| Slider | font scale (`main.rs:4192`) | stock egui rail+handle; `sliderBgInactive/Active` tokens absent |
| selectable_label | theme Escuro/Claro, surface tabs ×8 (`surface_ui.rs:476`), folder tabs narrow, quick reactions | egui selection fill radius6; surface tabs = wrapped text labels, not Telegram tab strip |
| DragValue | schedule hour/minute (`surface_ui.rs:1875-1881`) | stock spinbox look in calendar |
| Window | settings/delete/forward/secret×3/surface/miniapp-popup | stock title bar + ✕ + drag; surface window has no modal_frame/veil/anchor (`surface_ui.rs:470`) unlike settings — inconsistent; miniapp popup `Window::new("Mini App")` (`main.rs:2637`) |
| ScrollArea/bar | list, history, surface, forward, miniapp, call participants | stock floating bar, default colors, w10 everywhere (D11); SidePanel resize handle = egui separator |
| Separator | 21 | 1px `faint_bg`-ish line full width; official separators are inset/colored per surface (`menuSeparatorFg` only in menus ✓) |
| Spinner | login busy (`main.rs:3117`) | egui arc spinner vs radial loader 350ms |
| Menu popup frame | hamburger, secret "Menu" (text button!), context menus | frame themed (alpha244, r6, margin 0,8 ✓) but open/close instant, no scale anim; secret header uses literal `ui.menu_button("Menu")` (`main.rs:3763`) vs ⋮ icon |
| Labels/text | everywhere | no text selection in bubbles (official selectable), no link detection/coloring in message text, no @mention/#hashtag coloring, `.strong()` ≠ semibold (§3.3) |
| Emoji glyphs as icons | 🛍️ Mini app, 📞 banners, 🔒 secret header, ✕/←/⚙/⏮ text buttons | mono-emoji/text glyphs where official uses vector icons; `Icon::MoreVertical/Search/ChevronLeft/Close/Settings` exist but unused at those sites |

Custom-widget credit: rows, rail, bubbles, menu items, icon buttons,
avatar, wallpaper, ripple are genuinely hand-drawn and close to spec;
the leak is concentrated in **surface_ui.rs (entire window is stock egui
form UI)**, modals' buttons/inputs, login inputs, and call controls.

## 6. Build / packaging (exact commands)

```bash
# Desktop release (README.md:257, packaging/arch/PKGBUILD:15)
cargo build --release -p telegram-rust            # → target/release/telegram-rust
cargo build --release --locked -p telegram-rust   # PKGBUILD variant
./target/release/telegram-rust [--demo|--screenshot <png>|config-check|--version]

# Arch package
cd packaging/arch && makepkg -si
# runtime deps: libxkbcommon libxkbcommon-x11 wayland libglvnd

# Android APK (arm64-v8a, API36 target / min26, debug-signed)
./android/build-apk.sh
#   = cargo build --release -p telegram-rust-android --lib --target aarch64-linux-android
#     + aapt2 compile/link + javac/d8 PlatformBridge + zipalign -P 16 + apksigner
#   → dist/telegram-rust-android.apk (+ .sha256); needs SDK36/NDK28.2/JDK17 (android/README.md)
adb install -r dist/telegram-rust-android.apk

# Quality gates (README.md:305-306)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace        # count disputed, §1.3
```

`dist/` packaging is **manual, no script**: `telegram-rust-x86_64` (47MB
release binary copy), `telegram-rust-android.apk` (37MB) + `.sha256`,
`telegram-rust-source.tar.gz`, `telegram-rust.desktop`, `screenshot-*.png`,
`SHA256SUMS`, `fidelity/*.png`. Nothing in repo regenerates `dist/` wholesale
or the x86_64/source tarball/SHA256SUMS — only `build-apk.sh` writes into
`dist/`. Note `dist/screenshot-chat.png` and `screenshot-miniapp-motor.png`
are byte-identical (same SHA in SHA256SUMS) — one of them is mislabeled
(default demo = miniapp, so "chat" shot likely captured miniapp view).

## 7. Priority summary for fidelity round

1. **H** Top bar to spec h54 + search/⋮ actions, drop stock Mini-app button (D15).
2. **H** History structure: grouping, margins (16,6,56,2), date/service
   pills, unread bar, to-down button, inline time+checks (D19, D1).
3. **H** Chat row completeness: verified/type glyph, sent state, muted
   badge, pixel truncation, name/date colors+sizes (D17, D4–D6, D16).
4. **M** Composer flat (no boxed TextEdit), order emoji·field·attach·send,
   glyph 24, mic≠send (D20); reply/pinned bars h49 (D21).
5. **M** Replace stock buttons/checkbox/slider/TextEdit styling in
   surface+modals+login with light/active button + toggle + underline
   input helpers in theme.rs; set missing Visuals fields (§5).
6. **M** Call UI to palette tokens + vector icons instead of text glyphs (D2).
7. **M** Menu drawer (274+cover) or at least icon-only hamburger popup (D22);
   menu open/close animation; cursor PointingHand on rows/chips/rail.
8. **L** Wire unused metrics consts at call sites, fix README accent/test
   count/help TG_DEMO_VIEW list, add dist packaging + screenshot script.
