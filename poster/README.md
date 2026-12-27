# 40C3 info-beamer poster — BorrowChecker

Classical (non-AR) poster for the 40C3 info beamer, built strictly with the
official **40C3 "Model Citizens" style guide** (design assets CC0,
https://events.ccc.de/congress/2026/infos/styleguide/):

- **Fonts** (OFL): Jersey 10 for headings, Hack Bold (underlined) for
  (sub-)subheadings, Hack Regular for body — per the style guide's typography rules.
- **Colors** (sRGB IEC61966-2.1): dark interface B `#031202`, neutral A `#DFEED5`,
  key color 0 `#75B54B` for the frame/title accent, subcolors 1–11 for the
  feature-box accents and the palette strip (0–11).
- Square boxes, minimal basic-shape decoration ("less is more").

## Files

| File | What |
|---|---|
| `40c3-beamer.png` | 1920×1080 PNG — drop this on the info beamer (info-beamer static image) |
| `40c3-beamer-4k.png` | 3840×2160 PNG for higher-res screens |
| `40c3-beamer-2048x1024.png` | 2048×1024 (2:1) PNG, type auto-fitted to fill the width |
| `40c3-beamer.svg` / `40c3-beamer-2048x1024.svg` | vector sources (text flattened to paths, no font dependency at render time) |
| `gen_poster.py` | generator script (edit copy/layout here) — takes `W H OUT.svg` |
| `build/fonts/` | Jersey 10 + Hack TTFs (OFL) used to flatten the text |

## Regenerate

```sh
python3 gen_poster.py 1920 1080 40c3-beamer.svg
python3 gen_poster.py 2048 1024 40c3-beamer-2048x1024.svg
rsvg-convert -z 2 -o build/p1920-2x.png 40c3-beamer.svg        # 3840x2160 render
rsvg-convert -z 2 -o build/p2048-2x.png 40c3-beamer-2048x1024.svg  # 4096x2048 render
magick build/p1920-2x.png -resize 1920x1080 40c3-beamer.png
cp build/p1920-2x.png 40c3-beamer-4k.png
magick build/p2048-2x.png -resize 2048x1024 40c3-beamer-2048x1024.png
```

The layout is designed in a 1920×1080 space, uniformly scaled by
`min(W/1920, H/1080)`, and the title additionally auto-fits the canvas width —
so any beamer resolution works: `python3 gen_poster.py <W> <H> out.svg`.

Fonts are fetched from the npm registry (`@expo-google-fonts/jersey-10`,
`hack-font`); the 40C3 palette values are hardcoded in `gen_poster.py` from the
official style guide.
