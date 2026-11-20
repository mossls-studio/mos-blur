# mos_模糊 · mos_blur

EffectCraft 的像素效果（WebAssembly 插件，ABI 1）——**按图层蒙版做真正的边缘模糊**。

普通做法是「整层模糊 → 再用蒙版框选」，蒙版羽化只是把不透明度一路降下去，边缘的**内容**并没有被模糊处理过。
mos_模糊 反过来：蒙版的边缘决定**模糊得有多狠**，内容是真的被重采样、被周围像素抹开。

![三种做法对比](docs/compare.png)

![边缘放大对比](docs/edge-zoom.png)

## 它到底做了什么

1. 宿主交给插件的缓冲区是**这一图层已经乘过蒙版**的预乘 RGBA，所以 alpha 就是蒙版的覆盖率；
2. 由覆盖率算出每个像素的「有多靠近边缘」：要么直接用覆盖率（羽化基准 = 蒙版渐变），要么用两趟倒角距离场近似欧氏距离（羽化基准 = 距边缘，硬边蒙版也能长出固定宽度的羽化带）；
3. 按这个权重，在 `模糊大小` 与 `模糊大小 + 边缘羽化` 之间取若干档**真实的重采样模糊**，逐档线性交叉淡化（档数由 `质量` 决定，避免"清晰图和糊图叠加"的重影感）；
4. 模糊本身是对预乘 RGBA 的归一化卷积 —— 颜色和 alpha 一起被平均，所以边缘的内容会真的向外糊开、和周围混匀，而不是「清晰内容 × 越来越小的 alpha」。

`保留原不透明度` 打开时，输出沿用蒙版原来的 alpha，只让颜色按原 alpha 重新归一：轮廓完全不动，变糊的是内容。

纯 WebAssembly 插件拿不到蒙版的几何信息（那是原生 API 2 的 `padding()` / `layer_input()`），所以本插件的蒙版信息只能来自 alpha 通道；想要「亮度当蒙版」就把 `蒙版来源` 切成亮度。

## 参数

| 参数 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| 模糊大小 `size` | 0–400 | 8 | 整层的基础模糊半径。设 **0** 就是「只糊边缘」，芯子保持清晰 |
| 边缘羽化 `feather` | 0–400 | 40 | 边缘额外糊多少，同时也是羽化带的宽度 |
| 羽化曲线 `curve` | 线性 / 平滑 / 缓入 / 缓出 | 平滑 | 权重场 t 的重映射曲线 |
| 羽化基准 `basis` | 蒙版渐变 / 距边缘 | 距边缘 | 用覆盖率本身，还是用「离蒙版 0.5 等值线多远」来算权重 |
| 质量 `quality` | 快速 / 标准 / 高质量 | 标准 | 盒子模糊趟数 (1/2/2) × 交叉淡化档数 (2/3/5) |
| 蒙版来源 `source` | Alpha 通道 / 亮度 | Alpha | 覆盖率从哪取 |
| 保留原不透明度 `keep_alpha` | 勾选 | 关 | 关：真正卷积，边缘会糊开；开：锁住蒙版轮廓，只糊内容 |
| 强度 `mix` | 0–100 | 100 | 与原图混合的比例 |

## 常见玩法

- **只糊边缘（推荐起手）**：`模糊大小 = 0`、`边缘羽化 = 40`、`羽化基准 = 距边缘`。芯子纹丝不动，只有蒙版边缘一圈内容被糊开。
- **硬边蒙版 + 距边缘**：蒙版不羽化也能有一圈真实羽化带——这就是「边缘影响力羽化」最直观的用法。
- **保轮廓**：勾上 `保留原不透明度`，边缘的外形完全按蒙版走，糊的只是里面的内容。
- **软蒙版**：`羽化基准 = 蒙版渐变`，直接用蒙版现成的羽化渐变当模糊强度。

## 构建

```powershell
node build.js        # 出 4 种语言组合：dist/zh-zh、zh-en、en-zh、en-en
node build.js --variant=zh-zh
```

只需要 Rust（cargo），没有 npm 依赖。

需要 Rust 与 `wasm32-unknown-unknown` 目标：

```powershell
rustup target add wasm32-unknown-unknown
```

`build.js` 会按语言组合把 `src/manifest.json` 和 `src/i18n.json` 合并成 manifest，
用 `MOS_MANIFEST_FILE` 交给 `include_bytes!` 静态编进 wasm，并校验产物里嵌的确实是本语言的 manifest。

## 测试

```powershell
node tools/test_wasm.js
```

在 Node 里做假宿主：`ec_alloc(nparams*8 + w*h*16)` 拿到缓冲区，参数按 f64 写在前面、预乘 RGBA 像素写在后面，
调 `ec_render`，读回像素自己编码 PNG。输出在 `build/out/`：棋盘 / 椭圆 / 硬边蒙版 / 老做法 `naive_mask` 对照 / 三档质量。

断言覆盖：芯子不透明度保持 1、没有负色与越界 alpha、渲染确定性、`keep_alpha` 时 alpha 逐字节不动、
参数不足时不崩、以及与「均匀模糊 + 蒙版羽化」的差异大于阈值（证明不是同一回事）。

## 在 EffectCraft 里装

把 `dist/<语言组合>/mos_blur.wasm` 放进 `%APPDATA%\EffectCraft\Plug-ins\` 即可（或 `effect.plugins.install`）。
插件 id 是 `mos.blur`，分类 `MOS 模糊`。

## 关于这套插件

MOS 套件的一部分：形变组（mos_shake、mos_shrink）、视效组（mos_shadow、mos_lightwrap）、模糊组（mos_blur）。

## 许可证

AGPL-3.0-or-later，见 `LICENSE`。
