# Fonts

The fonts querydo carries (`../../src/fonts.rs`): fonts for code and for the rest of the interface. Each folder holds the files as their makers released them and the font's license, the SIL Open Font License 1.1. `scripts/notices.sh` adds each license to `THIRD_PARTY_LICENSES.html` of the app.

## Code

| Folder | Font | Files | From | Version |
|---|---|---|---|---|
| `jetbrains-mono` | JetBrains Mono NL, shown as JetBrains Mono: the cut without ligatures | Regular, Bold, Italic | [JetBrains/JetBrainsMono](https://github.com/JetBrains/JetBrainsMono), `fonts/ttf/` | v2.304 (`cd5227b`) |
| `cascadia-mono` | Cascadia Mono | variable, upright and italic | [google/fonts](https://github.com/google/fonts), `ofl/cascadiamono/`: Google Fonts builds it from v2407.24 of [microsoft/cascadia-code](https://github.com/microsoft/cascadia-code) | `3dd7884` |
| `source-code-pro` | Source Code Pro | Regular, Bold, Italic (`It`) | [adobe-fonts/source-code-pro](https://github.com/adobe-fonts/source-code-pro), `TTF/` | 2.042R (`803b7e2`) |
| `ibm-plex-mono` | IBM Plex Mono | Regular, Bold, Italic | [IBM/plex](https://github.com/IBM/plex), `packages/plex-mono/fonts/complete/ttf/` | `@ibm/plex-mono@2.5.0` (`2f9ba1b`) |
| `fira-mono` | Fira Mono | Regular, Bold | [mozilla/Fira](https://github.com/mozilla/Fira), `ttf/` | 4.202 (`48a8d0a`) |
| `mona-sans-mono` | Mona Sans Mono | Regular, Bold | [github/mona-sans](https://github.com/github/mona-sans), `fonts/static/ttf/` | v2.0.27 (`0f7dc66`) |
| `pt-mono` | PT Mono | Regular | [google/fonts](https://github.com/google/fonts), `ofl/ptmono/` | `90a4e69` |

- Menlo and Monaco, the other two fonts of the list, come with macOS; Apple's license does not let another app carry them. A build for Linux leaves them out of the list.
- On macOS the app uses the PT Mono of the system, which has a bold this one lacks: a font the app adds hides an installed family of the same name. Builds for other systems carry this file.
- Styles that are not here draw as the regular: Cascadia Mono has no bold (GPUI reads one weight of a variable font), Fira Mono, Mona Sans Mono and PT Mono have no italic. Monaco of macOS has neither.

## Interface

| Folder | Font | Files | From | Version |
|---|---|---|---|---|
| `geist` | Geist | Regular, Medium, SemiBold, Bold | [vercel/geist-font](https://github.com/vercel/geist-font), `fonts/Geist/ttf/` | v1.9.2 (`ef2597c`) |
| `ibm-plex-sans` | IBM Plex Sans | Regular, Medium, SemiBold, Bold | [IBM/plex](https://github.com/IBM/plex), `packages/plex-sans/fonts/complete/ttf/` | `@ibm/plex-sans@2.0.0` (`2e90fe3`) |
| `inter` | Inter | Regular, Medium, SemiBold, Bold | `Inter-4.1.zip` of the v4.1 release of [rsms/inter](https://github.com/rsms/inter), `extras/ttf/`; the license is `LICENSE.txt` of the repo at the tag, the same as in the zip | v4.1 (`e3a3d4c`; zip SHA-256 `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`) |
| `mona-sans` | Mona Sans | Regular, Medium, SemiBold, Bold | [github/mona-sans](https://github.com/github/mona-sans), `fonts/static/ttf/` | v2.0.27 (`0f7dc66`) |

- System, the first font of the list and the default, is the font of macOS (SF Pro); Apple's license does not let another app carry it.
- An interface font needs the four weights the app draws with, as four static files: GPUI reads one weight of a variable font.

## Changing a font

Download its files from the same place at a tagged version and check each against the hash git gives it there (`git hash-object <file>`); for Inter, check the SHA-256 of the release zip and take the files out of it. Update this table and `README.vi.md`, then run `cargo test -p qd-desktop --lib fonts`. The tests read every file: its family name; for code, a regular among the files and one width for every printable ASCII character; for the interface, the four weights and every accented letter of Vietnamese. They also check that `scripts/notices.sh` lists every folder the macOS app carries.
