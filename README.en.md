# mos_blur

A pixel effect for EffectCraft (WebAssembly plug-in, ABI 1) that blurs **through the layer's mask** instead of fading it.

The usual recipe — blur the whole layer, then mask it — only ramps opacity at the edge; the content there is never actually blurred.
mos_blur turns it around: the distance to the mask edge drives **how much blur** each pixel gets, and the pixels are re-sampled for real.

![Comparison](docs/compare.png)

![Edge zoom](docs/edge-zoom.png)

## How it works

1. The buffer handed to a plug-in is the layer **with its masks already applied**, premultiplied RGBA — so alpha *is* the mask coverage.
2. Coverage becomes an "edge-ness" weight: either the coverage itself (**Mask Gradient**), or a two-pass chamfer distance transform from the 0.5 contour (**Edge Distance**, which grows a fixed-width feather band even on a hard mask).
3. Between `Blur Size` and `Blur Size + Edge Feather` several genuinely blurred versions are cross-faded in linear steps (count set by `Quality`, so you don't get the "sharp photo + blurred photo" ghosting of a two-tap blend).
4. The blur is a normalized convolution over premultiplied RGBA: colour and alpha are averaged together, so edge content really smears into its neighbours instead of staying sharp under a shrinking alpha.

With `Keep Original Opacity` on, the original alpha is written back and colour is renormalised to it — the silhouette never moves, only the content inside it gets blurred.

A pure WebAssembly plug-in cannot read mask geometry (that is native API 2 territory: `padding()`, `layer_input()`), so `Mask Source = Layer Mask` means the merged mask coverage the host already folded into alpha: whatever combination of rectangular, elliptical or hand-drawn masks the layer carries — in any mode — arrives there. Switch the source to Luminance to use brightness as the matte instead.

## Parameters

| Parameter | Type | Default | Meaning |
| --- | --- | --- | --- |
| Blur Size `size` | 0–400 | 8 | Base radius for the whole layer. Set **0** to blur only the rim |
| Edge Feather `feather` | 0–400 | 40 | Extra blur at the edge, and the width of the feather band |
| Feather Curve `curve` | Linear / Smooth / Ease In / Ease Out | Smooth | Remap of the weight field |
| Feather Basis `basis` | Mask Gradient / Edge Distance | Edge Distance | Drive the blur from coverage, or from the distance to the mask contour |
| Quality `quality` | Fast / Standard / High | Standard | Box passes (1/2/2) × cross-fade taps (2/3/5) |
| Mask Source `source` | Layer Mask / Luminance | Layer Mask | Where the coverage comes from |
| Keep Original Opacity `keep_alpha` | checkbox | off | Off: true convolution, the edge dissolves. On: lock the silhouette, blur only the content |
| Amount `mix` | 0–100 | 100 | Blend with the original |

## Recipes

- **Rim only**: `Blur Size = 0`, `Edge Feather = 40`, `Feather Basis = Edge Distance`. Centre stays untouched, only the rim bleeds.
- **Hard mask, real feather**: no mask feather needed — `Edge Distance` invents the band from the mask contour.
- **Keep the silhouette**: enable `Keep Original Opacity`.
- **Soft masks**: `Feather Basis = Mask Gradient` uses the mask's own gradient as the blur strength.

## Two things that look like "the mask does nothing"

![Adjustment layer vs pre-composed layer](docs/adjustment-vs-layer.png)

**1. The mask mode has to be `Add`.** A freshly created mask can default to `None`, which in this host means the mask takes no part in rendering — the effect then covers the whole frame and the mask looks lost.

**2. The effect has to sit on the layer itself, not on an adjustment layer.** The host hands the plug-in the layer's own pixels with its mask already multiplied into alpha. An adjustment layer's mask is applied *after* the effect, so the plug-in only ever sees alpha = 1: it cannot see the mask contour and cannot grade the blur. On an adjustment layer you get a uniform blur from `Blur Size`, and `Edge Feather` falls back to adding to that uniform radius.

To blur "everything below" with a real gradient: select those layers, pre-compose them (Ctrl+Shift+C), draw the mask on the pre-comp layer (`Add`, mask feather 0), then apply mos_blur with `Blur Size = 0`, `Edge Feather = <max radius>`, `Feather Basis = Edge Distance`.

## Build

```powershell
node build.js        # dist/zh-zh, zh-en, en-zh, en-en
node build.js --variant=en-en
```

Requires Rust with the `wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`).
`build.js` merges `src/manifest.json` with `src/i18n.json` per language variant, hands the manifest to
`include_bytes!` via `MOS_MANIFEST_FILE`, and verifies the built wasm actually embeds that variant.

## Test

```powershell
node tools/test_wasm.js
```

Runs the wasm in a fake Node host (`ec_alloc(nparams*8 + w*h*16)`, f64 params, premultiplied f32 pixels,
`ec_render`, read back, encode PNG) and drops checker / ellipse / hard-mask / naive-reference / quality renders in `build/out/`.

## Install

Copy `dist/<variant>/mos_blur.wasm` into `%APPDATA%\EffectCraft\Plug-ins\` (or use `effect.plugins.install`).
Plug-in id `mos.blur`, category `MOS Blur`.

## License

AGPL-3.0-or-later — see `LICENSE`.
