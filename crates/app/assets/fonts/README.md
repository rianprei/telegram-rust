# Open Sans embutida

Fonte oficial do Telegram Desktop, embutida no binário via
`include_bytes!` em `crates/app/src/theme.rs` (`install_fonts`):

- `OpenSans-Regular.ttf` — fonte principal (`FontFamily::Proportional`)
- `OpenSans-SemiBold.ttf` — família `tg-bold` (nome/títulos, semibold 13)
- `OpenSans-Bold.ttf` — família `tg-bold-true` (badge 12 bold)
- `OpenSans-Italic.ttf` — família `tg-italic`

Origem: repositório oficial do projeto Open Sans,
https://github.com/googlefonts/opensans (`fonts/ttf/`), baixado em
2026-12-25. Licença: SIL Open Font License 1.1, arquivo `OFL.txt`
nesta pasta (Copyright 2020 The Open Sans Project Authors).

SHA-256 dos arquivos como baixados:

- OpenSans-Regular.ttf: c53aceea2dcf5b4098099c0c4d0a061d17e178a049317b42a422b1a9f7f8eb59
- OpenSans-SemiBold.ttf: 4a413711684a9dd564ef0f1c10cb62b5d9f7eb6df2cff962f5341a6ecd5f64ae
- OpenSans-Bold.ttf: 27da758f4dcac9a65abe914c13b463b42982b9909bc65713424099f4810bd1e6
- OpenSans-Italic.ttf: 93bc1bb6abf4e6b7c75d7131714061d5b57cc478abcabe4cb3519bb38fb917aa
- OFL.txt: 01cd5ffb3a528c219a86e49a814c6c53bd8a69b9a3c305dd237074ba1c811af7
