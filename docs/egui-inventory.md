# Lekuvo UI inventory for egui migration (2026-12-12)

Source: `app/index.html` 87,016 B + `app/01-notch.css` 9,548 B + 4 theme
sheets (~1.2 KB each: classic/dusk/meadow/sunset). State pushed from Rust
via `write_state` (28 keys, grep-verified in crates/lekuvo-app/src).
Fonts: Outfit 400/600/700, Nunito 400/600/700/800 (TTF in app/fonts).
Icons: PNG sets in app/icons (+ tabs/, ui/ subdirs), lucide-derived.
Mascot: NOT DOM — sprite blit into frame buffer (lekuvo-mascot
SpriteStore/composite), 12 moods.

## Shell (always present)
| Widget | State | Complexity |
|---|---|---|
| Pill (collapsed) clock + mascot + chips | clock, tucked, zone | S |
| Card surface/wash, grip (drag), pin, close, exit(arm) | expanded, pinned, exit.armed | S |
| Tab bar: music/ai/home/noise/focus/board/todo/mixer/mirror/system | tab | S |
| Toast + 2 actions | toast, toast.visible | S |
| Chips wifi/bt/dnd/dark | live | S |
| Themes classic/dusk/meadow/sunset | theme | S (palette swap) |

## Panels (one active at a time in egui design)
| Panel | Widgets | State keys | Complexity |
|---|---|---|---|
| Music | art, title/artist, seek 0-9 segments, prev/play/next, lyrics line | hasMedia, hasArt, media.pos/left/pct, lyrics.has | M (art texture, seek hit-test) |
| AI | quota/usage rows, refresh, error state | ai.has, ai.error | S-M (collector-fed list) |
| Home (ghome) | 8 device toggles ghome-0..7, all on/off, refresh | home.has/active/total/busy/error/live | M (grid + busy state) |
| Noise | 8 sound toggles (deep/fire/forest/kalimba/night/rain/waves/wind) | (noise.rs) | S (toggle grid) |
| Focus | pomodoro timer, mode focus/break, toggle/skip/reset | (extras.rs) | S-M (timer ring/text) |
| Board | calendar month grid cal-prev/next + nudges 0-2 | cal.days, cal.today | M (grid layout, heaviest) |
| Todo | todo-0..2 rows, add/clear | todos (array) | M (text input = hardest in egui custom host: keyboard events via X11) |
| Mixer | per-app volume sliders | (extras.rs) | M (sliders) |
| Mirror | mascot-mirror/full preview, mirror btn | — | S |
| System | stats rows | live | S |

Complexity: S ≤ half day, M ~1 day incl. state wiring. Total panels
≈ 6-8 worker-days after shell; shell+bench is phase 1.

## Migration notes
- Only active panel is built per frame in egui (immediate mode) — the
  87 KB all-panels DOM cost disappears by construction.
- Text input (todo) needs X11 key events forwarded as egui Event::Text;
  host currently forwards pointer only — phase 2 item.
- Album art + icons become egui textures (image crate already dep).
- Mascot stays a blit after egui raster, with motion.rs squash-stretch.
