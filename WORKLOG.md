# 工作日志 · mos_模糊（mos.blur）

> 交接用。换环境/换模型后先读这一份，再动手。
> 最后更新：2026-11-20 23:20（已并入 MOS 套件安装器 1.2.0）

---

## 1. 一句话现状

插件已经**能用**：`D:\mossls\mos\模糊\mos_模糊` 是一个完整的独立项目（Rust → wasm，4 种语言组合），
测试全绿，在 EffectCraft 里实测过「蒙版驱动模糊」，也已经装进 `%APPDATA%\EffectCraft\Plug-ins\mos_blur.wasm`。
**2026-11-20 起已并入 MOS 套件**（`D:\mossls\mos\suite`）：安装器 1.2.0 会装它，效果面板里独立成「MOS 模糊 / MOS Blur」组。

## 2. 任务与目标演进

1. （m00001）写一个 EffectCraft 模糊插件，名字看目录（`mos_模糊`），属于 MOS 套件「模糊组」；
   要根据图层蒙版模糊；普通做法「模糊 + 蒙版框选」的羽化只是降不透明度，**要真实的边缘影响力羽化**。
2. （m00224 起）用户要求：`蒙版来源` 这个参数应该就是「图层蒙版」。
3. （m00739）用户点明最典型的用法：**加一个调整图层 → 框选一个区域（蒙版）→ 不用叠加模式 → 加这个效果，框选内就糊**。
4. （m00846）用户要换环境，让写这份日志对接。

## 3. 目录与文件

```
D:\mossls\mos\模糊\mos_模糊\
├─ src\lib.rs            # 全部渲染逻辑（no_std cdylib，约 520 行，含中文注释）
├─ src\manifest.json     # 8 个参数、id="mos.blur"、api=2、category="MOS 模糊"
├─ src\i18n.json         # 中英文名称/描述/参数名/选项/分组
├─ build.js              # 4 变体构建：localize → cargo → 校验嵌入的 manifest → dist\<variant>\
├─ tools\test_wasm.js    # Node 假宿主 + 自写 PNG 编码 + 8 条断言 + 出图 build\out\*.png
├─ dist\zh-zh|zh-en|en-zh|en-en\mos_blur.wasm  (+ README.md)
├─ dist\mos_blur\        # zh-zh 的别名（套件安装器按目录找）
├─ docs\compare.png      # 三种做法对比（README 首图）
├─ docs\edge-zoom.png    # 边缘放大 1.5 倍对比
├─ README.md / README.en.md
├─ Cargo.toml / Cargo.lock / package.json / LICENSE(AGPL) / .gitignore
└─ scratch\              # 所有一次性命令 JSON、脚本、渲染图（不进 git）
```

## 4. EffectCraft wasm 插件契约（踩过坑的版本）

- 导出：`memory`、`ec_api_version()->1`、`ec_manifest_ptr()->1024`、`ec_manifest_len()`、
  `ec_alloc(n)->ptr`、`ec_render(pixels,w,h,params,nparams,time,scale)->0|1`。
- **manifest 的 `api:2` 和 wasm ABI 版本无关**：`ec_api_version` 返回 1，宿主照样认（mos_shadow 也是这么干的）。
  `api:2` 只为了能用参数 `group` 分组。
- 像素：**预乘 RGBA f32**，行主序，原地改；`w*h*16` 字节。可能是预览分辨率，`scale` = 缓冲像素 / 图层像素，
  所以像素单位参数要乘 `scale`（本插件对 `size`/`feather` 都乘了）。
- 参数：按 manifest 声明顺序摊平成 **f64**（`params + 8*i`），slider/checkbox/popup 各占 1，point 占 2，color 占 4。
  **别用 Float32Array 写参数**——测试脚本一开始就是这么错的，结果全部参数读成 0，四张图 hash 完全一样（假通过）。
- 宿主每帧调用一次 `ec_alloc(nparams*8 + w*h*16)`：先参数后像素。本插件 `ec_alloc` 永远返回固定 arena 起点、
  每帧重置游标（拿初始线性内存末端当 arena），所以临时缓冲不泄漏。
- 纯 wasm 沙箱：无 import（无文件/网络/时钟）、wasmi 解释执行、有燃料预算、1 GiB 上限。
  本插件只用加减乘除和比较，不用 libm。

## 5. 算法（lib.rs）

1. **覆盖率** `tbuf`：`source=0` 取 alpha（宿主已把蒙版乘进来）；`source=1` 用亮度（先解预乘）。
2. **权重场 t**：
   - `basis=1 距边缘`：两趟倒角距离场（D1=1, D2=1.4142136，覆盖率<0.5 的像素当种子），`t = ramp(1 - d/feather)`；
   - `basis=0 蒙版渐变`：`t = ramp(1 - coverage)`；
   - `feather<=0`：t 全 0（只按 `size` 均匀糊）。
   - **回退**：距离场一个种子都没找到（缓冲区里没有蒙版边缘）时，把整张图当作边缘（t=1），
     按 `size+feather` 均匀糊——否则 `size=0` 在调整图层上会静默什么都不做。
3. **多档真实模糊 + 交叉淡化**：`acc = blur(input, size)`；`taps` 档里第 k 档 `blur(size + feather*k/(taps-1))`，
   用 `t` 分段线性插值（逐档 `lerp(acc, tmp_k, clamp(t*steps-(k-1)))`）。避免「清晰图叠糊图」的重影。
4. **合成**：`keep_alpha` 时 `rgb *= oa/ba`、`alpha = oa`（锁轮廓，只糊内容）；`mix<1` 时与原图混合；
   最后按预乘约束 `rgb = clamp(rgb, 0, na)`。

`quality` → `(passes, taps)`：0 快速 `(1,2)`、1 标准 `(2,3)`、2 高质量 `(2,5)`。

## 6. 参数（下标 = f64 顺序，改顺序必须同步 lib.rs 的 `p(i)`）

| i | id | 名称 | 类型 | 默认 | 说明 |
|---|---|---|---|---|---|
| 0 | size | 模糊大小 | slider 0–400 | 8 | 整层基础模糊；0 = 只糊边缘 |
| 1 | feather | 边缘羽化 | slider 0–400 | 40 | 边缘额外糊多少 / 羽化带宽度 |
| 2 | curve | 羽化曲线 | popup 4 项 | 1 平滑 | ramp 重映射 |
| 3 | basis | 羽化基准 | popup 2 项 | 1 距边缘 | 0=蒙版渐变 |
| 4 | quality | 质量 | popup 3 项 | 1 标准 | 趟数/档数 |
| 5 | source | 蒙版来源 | popup 2 项 | 0 图层蒙版 | 1=亮度 |
| 6 | keep_alpha | 保留原不透明度 | checkbox | false | true 时锁轮廓 |
| 7 | mix | 强度 | slider 0–100 | 100 | 与原图混合 |

宿主把这些 popup 解析成 `type:"enum"`、slider 解析成 `type:"scalar"`（不是 "slider"，别被文档例子误导）。

## 7. 关键结论与坑（最值钱的部分）

- **普通图层**：宿主交给效果的像素 = 该图层**已乘过蒙版**的预乘像素 → alpha 就是蒙版覆盖率，
  `basis=距边缘`、`edge feather` 全部成立。已用探针（把 alpha 写进 RGB）验证过。
- **调整图层**：buffer 里 **alpha 全是 1**，蒙版是在效果**之后**才生效的 → 插件看不到蒙版几何。
  所以：
  - `size>0` 时 = 框选区里均匀糊 ✓（用户要的用法）；
  - `feather` 在调整图层上**不产生分级**（这是引擎限制，不是 bug）；
  - 之前的版本 `size=0 + feather>0` 在调整图层上完全无效果，已用「无种子回退」修掉（commit `4e6e9ad`）。
- **`keep_alpha=true` 在调整图层上会让效果整个消失**（输出 alpha 跟着内容 alpha 走，合成时被丢掉）。
  调整图层上别开它。
- **蒙版模式 `None` 等于没启用**（2026-11-20 实测）：新建蒙版默认可能是 `None`，此时蒙版完全不参与渲染，
  效果作用于整帧，用户会以为「蒙版掉了」。讲蒙版驱动之前先确认蒙版模式是 `Add`。
  对照图在 `docs/adjustment-vs-layer.png`（调整图层整块糊 vs 预合成层真递减），README 里也写了这两条。
- **外部 helper 也拿不到蒙版路径**：`mos_灯光混合` 的 README 明确写了「AE 蒙版路径无法传给 helper」，
  所以「调整图层 + 蒙版做真羽化」在当前宿主里没有可行路径，只能改图层结构（普通层 / 预合成层）。
- 纯色 + `keep_alpha` 时「看不出变化」是正常的：alpha 不变、颜色本来就均匀 → 曾经为此误判成 bug，
  先用 probe 版 wasm（把参数编码成纯色写满画面）排除了宿主，再用 trace 标记确认路径跑完。
  **排查套路保留在 `scratch\`**：`probe_alpha.wat`、`mkprobe.js`、`addtrace.py`、`lib.rs.bak`。
- `renderQueue.add` 的 `comp` **必须给 id 或名字**，给 `1` 会报 `no composition 1`；
  输出文件会自动加帧号（`probe.png` → `probe_00000.png`）。
- `effect.plugins.install` 在 CLI 会话里不可用（`this session has no settings folder...`）→ 直接复制文件到
  `%APPDATA%\EffectCraft\Plug-ins\`。
- CLI 新会话**不会**自动扫描 Plug-ins（`effect.plugins.list` 是空的），要用 `effect.plugins.load {path}` 当场加载。
- 文字图层的 layer 空间 ≠ comp 空间：给文字层加蒙版时 rect 用图层坐标；跨图层区域用 `layer.precompose`
  包成 precomp 后，layer 空间就等同 comp 空间。
- `prop.set` 支持 checkbox：`{"path":"effects/#1/keep_alpha","value":true}`。

## 8. 常用命令

```powershell
cd "D:\mossls\mos\模糊\mos_模糊"
node build.js                     # 4 变体 → dist\<variant>\mos_blur.wasm
node build.js --variant=zh-zh     # 单个
node tools/test_wasm.js           # 假宿主测试 + 出图到 build\out\
Copy-Item dist\zh-zh\mos_blur.wasm "$env:APPDATA\EffectCraft\Plug-ins\mos_blur.wasm" -Force
# 或者走套件安装器（会一并带上其他 4 个效果）
powershell -ExecutionPolicy Bypass -File "D:\mossls\mos\suite\installer\build.ps1"   # → suite\release\MOS-Suite-Setup-1.2.0.exe
```

在 EffectCraft 里跑一段命令（JSON 数组，`run --commands`）：

```powershell
$cli = "C:\Program Files\EffectCraft\effectcraft-cli.exe"
@'
[
  {"id":"effect.plugins.load","params":{"path":"D:\\mossls\\mos\\模糊\\mos_模糊\\dist\\zh-zh\\mos_blur.wasm"}},
  {"id":"comp.new","params":{"name":"T","width":960,"height":540,"frameRate":30,"duration":1,"background":"#0b0b0e"}},
  {"id":"layer.newSolid","params":{"name":"Back","color":"#1b1d24","width":960,"height":540}},
  {"id":"layer.newText","params":{"text":"BLUR ZONE","name":"Txt","size":150,"fill":"#e8ecf4","position":[480,270]}},
  {"id":"layer.newAdjustment","params":{"name":"Adj"}},
  {"id":"layer.addMask","params":{"layer":"Adj","shape":"ellipse","rect":[280,110,400,320]}},
  {"id":"layer.mask.set","params":{"layer":"Adj","mask":1,"field":"feather","value":40}},
  {"id":"effect.apply","params":{"layer":"Adj","effect":"mos.blur"}},
  {"id":"prop.set","params":{"layer":"Adj","path":"effects/#1/size","value":0}},
  {"id":"prop.set","params":{"layer":"Adj","path":"effects/#1/feather","value":70}},
  {"id":"renderQueue.add","params":{"comp":"T","format":"png","output":"D:\\mossls\\mos\\模糊\\mos_模糊\\scratch\\t.png","timeSpan":"custom","start":0,"end":0.03,"frameRate":30,"channels":"rgb"}},
  {"id":"renderQueue.render","params":{"wait":true}}
]
'@ | Set-Content -Encoding utf8 scratch\t.json
& $cli run --commands scratch\t.json
```

看图/量差异用 DSH 自带 python（系统 python 没有 PIL）：

```powershell
$py = "C:\Users\koggua\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"
& $py -c "from PIL import Image; print(Image.open(r'scratch\t_00000.png').size)"
```

## 9. 性能

1280×720 渲染 10 帧：带效果 4.51 s vs 不带 4.37 s → **≈14 ms/帧**（wasmi 解释执行）。
4K 全分辨率会慢十倍左右；预览时把 `质量` 调低。

## 10. 遗留 / 下一步

1. ~~**套件安装器接入**~~ **已完成**（安装器 1.2.0，2026-11-20）。改动：
   - `suite\installer\src\InstallerCore.cs`：`Components()` 加 `blur / mos_blur.wasm / 0.1.0 / group=blur`，`Has()` 加 `blur → mos_blur.wasm`，
     卸载 `known[]` 加 `Plug-ins\mos_blur.wasm`，`SuiteVersion` → `1.2.0`；
   - `suite\installer\src\L10n.cs`：`EffectName("blur")` → `mos_模糊 / mos_blur`，`GroupName("blur")` → `MOS 模糊 / MOS Blur`，
     hero / 卸载文案改成「5 个效果」；
   - `suite\installer\src\InstallerForm.cs`：组件卡从**两列改三列**（形变 / 视效 / 模糊），窗口 760 → 880 dp，
     `groupLabels` 旁边新增 `groupIds`，`ApplyNames()` 不再写死 `i==0?"deform":"vfx"`；
   - `suite\installer\build.ps1`、`suite\build.ps1`：payload 与构建流程加 `模糊\mos_模糊`；
   - `suite\docs\zh\安装说明.md`、`docs\en\Install-Guide.md`、`README.md`、四张界面截图同步更新。
   - 自测：`MOS-Suite-Setup-1.2.0.exe /S /dir=<临时目录>` 装出 `Plug-ins\mos_blur.wasm`（哈希与 `dist\zh-zh` 一致），
     `effect.plugins.load` 能读出 `mos.blur / 8 参数 / 0.1.0`，`/S /uninstall` 清干净。安装器仓库那次提交见 `suite` 仓库 log。
2. **远端仓库**：本地已 `git init`（4 个 commit），没配 remote（mos-shake 那几个仓库也没有 remote，是手动推的）。
   套件 README 里这一行现在写的是「本地仓库，尚未推送」，推送后要改成仓库链接。
3. **调整图层上按蒙版羽化分级：当前宿主没有可行路径。** wasm 拿不到蒙版几何；外部 helper 同样不行
   （`mos_灯光混合` 的 README 记了「AE 蒙版路径无法传给 helper」）。只能用图层结构绕：普通层 / 预合成层，
   alpha 就是蒙版覆盖率。若宿主以后开放蒙版接口，再考虑 helper 方案。
4. 可选：`padding` 类边缘处理（wasm 不支持）、更大半径的性能优化（可分离 + 下采样）。

## 11. 环境注意

- `rustup target add wasm32-unknown-unknown` 直连官方源会卡；用镜像：
  `$env:RUSTUP_DIST_SERVER='https://rsproxy.cn'; $env:RUSTUP_UPDATE_ROOT='https://rsproxy.cn/rustup'`。
- 仓库里没有 node_modules：本插件构建只依赖 cargo（wabt 是 mos_shake 那套 WAT 插件要用的）。
- 字体（做对比图用）：`C:\Windows\Fonts\msyh.ttc`。
- git 身份已配：`KOGGUA-EDIT <kongkongguang@gmail.com>`；提交信息用英文、`类型: 一句话` 风格。
