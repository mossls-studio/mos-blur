# mos_blur

A pixel effect for EffectCraft (WebAssembly plug-in, ABI 1) that blurs **through the layer's mask** instead of fading it.

The usual recipe — blur the whole layer, then mask it — only ramps opacity at the edge; the content there is never actually blurred.
mos_blur turns it around: the distance to the mask edge drives **how much blur** each pixel gets, and the pixels are re-sampled for real.

![Comparison](docs/compare.png)

![Edge zoom](docs/edge-zoom.png)

## How it works

1. **Direct vector mask path ingestion** (`ec_set_masks`, new in v0.2.0): when `Mask Source = Layer Mask` and the host supplies the layer's vector mask polygons (including on **Adjustment Layers** and masks set to **`None`**), the plug-in rasterises the polygons directly and computes a two-pass signed chamfer distance field (SDF), supporting built-in **`Mask Expansion`** and **`Invert Mask`**. When no vector paths are present or `Mask Source` is set to **`Alpha Channel`** / **`Luminance`**, it falls back to buffer alpha or pixel luminance.
2. The SDF or coverage becomes a blur transition weight:
   - **Edge Distance**: grows a symmetric transition band of width `Edge Feather` across the mask boundary.
   - **Mask Region Ramp**: keeps full blur (`Blur Size + Edge Feather`) inside the mask and transitions smoothly to `Blur Size` outside across the `Edge Feather` band (like Compound Blur's ramp).
   - **Mask Gradient**: drives the blur directly from soft alpha/luminance coverage.
3. Between `Blur Size` and `Blur Size + Edge Feather` several genuinely blurred versions are cross-faded in linear steps (count set by `Quality`, so you don't get the "sharp photo + blurred photo" ghosting of a two-tap blend).
4. The blur is a normalized convolution over premultiplied RGBA: colour and alpha are averaged together, so edge content really smears into its neighbours instead of staying sharp under a shrinking alpha.

With `Keep Original Opacity` on, the original alpha is written back and colour is renormalised to it — the silhouette never moves, only the content inside it gets blurred.

## Parameters

| Parameter | Group | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| Blur Size `size` | — | 0–400 | 8 | Base radius for the whole layer. Set **0** to blur only the transition / mask region |
| Quality `quality` | — | Fast / Standard / High | Standard | Box passes (1/2/2) × cross-fade taps (2/3/5) |
| Amount `mix` | — | 0–100 | 100 | Blend with the original |
| Edge Feather `feather` | Edge Feather | 0–400 | 40 | Extra blur radius and width of the blur feather transition band |
| Feather Curve `curve` | Edge Feather | Linear / Smooth / Ease In / Ease Out | Smooth | Remap of the weight field |
| Feather Basis `basis` | Edge Feather | Mask Gradient / Edge Distance / Mask Region Ramp | Edge Distance | Drive the blur from coverage, distance to contour, or full interior ramp |
| Mask Expansion `expansion` | Edge Feather | -400–400 | 0 | Expand (positive) or contract (negative) the mask boundary inside the effect (pixels) |
| Invert Mask `invert` | Edge Feather | checkbox | off | Invert the mask region inside the effect |
| Mask Source `source` | Mask & Channels | Layer Mask / Luminance / Alpha Channel | Layer Mask | Vector layer mask paths (with alpha fallback), luminance, or alpha channel |
| Keep Original Opacity `keep_alpha` | Mask & Channels | checkbox | off | Off: true convolution, the edge dissolves. On: lock the silhouette, blur only the content |

## Recipes

- **Compound-Blur-style variable blur on an Adjustment Layer or regular layer (Recommended)**:
  1. Draw a mask on the layer (or **Adjustment Layer**) and **set the layer's Mask Mode to `None`** — the host won't clip the layer's opacity, while `mos_blur` still ingests the vector mask path!
  2. Set `Blur Size = 0`, `Edge Feather = 40`, `Feather Basis = Mask Region Ramp` (or `Edge Distance`), and fine-tune with `Mask Expansion` and `Invert Mask`.
- **Rim only**: `Blur Size = 0`, `Edge Feather = 40`, `Feather Basis = Edge Distance`. Centre stays untouched, only the rim bleeds.
- **Keep the silhouette**: enable `Keep Original Opacity`.

## Usage Tip: Set the Layer's Mask Mode to `None`

![Adjustment layer vs pre-composed layer](docs/adjustment-vs-layer.png)

**1. Set the layer's mask mode to `None`.**
If you leave the mask mode on `Add` and feather the layer mask itself, the host performs *layer opacity feathering* (clipping the post-effect layer), not true *blur radius feathering*. Because `mos_blur` ingests the layer's vector mask paths directly via `ec_set_masks`, **set the mask mode to `None`** so the host does not clip the layer and `mos_blur` handles the blur feather transition, `Mask Expansion`, and `Invert Mask` entirely on its own.

**2. Works directly on Adjustment Layers!**
With `ec_set_masks`, you can draw a mask (mode `None`) directly on an **Adjustment Layer** and apply `mos_blur` without pre-composing the layers below. On older hosts without `ec_set_masks`, it automatically falls back to reading buffer alpha.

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
