// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 MOSSLS

// tools/test_wasm.js — 在 Node 里当假宿主，离线跑 mos_blur.wasm，出 PNG 供肉眼检查。
//
//   node tools/test_wasm.js                 测 dist/zh-zh/mos_blur.wasm
//   node tools/test_wasm.js --wasm=xxx.wasm 指定产物
//
// 假宿主照 documented ABI 来：
//   base = ec_alloc(nparams*8 + w*h*16)
//   参数按声明顺序写 f64 到 base，像素写 pre乘 RGBA f32 到 base+nparams*8
//   ec_render(pixPtr, w, h, paramsPtr, nparams, time, scale)
// 然后读回像素、自己编码 PNG。

const fs = require('fs');
const path = require('path');
const zlib = require('zlib');

const ROOT = path.resolve(__dirname, '..');
const OUT = path.join(ROOT, 'build', 'out');

// ------------------------------------------------------------------ PNG
const CRC_TABLE = (() => {
  const t = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([len, body, crc]);
}

function writePng(file, w, h, rgba8) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // colour type RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;
  const stride = w * 4;
  const raw = Buffer.alloc((stride + 1) * h);
  for (let y = 0; y < h; y++) {
    raw[y * (stride + 1)] = 0; // filter: none
    rgba8.copy(raw, y * (stride + 1) + 1, y * stride, y * stride + stride);
  }
  const png = Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw, { level: 6 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
  fs.writeFileSync(file, png);
}

// ------------------------------------------------------------------ 数学
const clamp01 = (v) => (v < 0 ? 0 : v > 1 ? 1 : v);
const smoothstep = (t) => {
  const x = clamp01(t);
  return x * x * (3 - 2 * x);
};

// 画在灰蓝底上，方便看羽化边缘
function background(x, y) {
  const stripe = ((x + y) >> 5) & 1;
  return stripe ? [0.16, 0.18, 0.22] : [0.11, 0.12, 0.15];
}

function composite(px, w, h) {
  const out = Buffer.alloc(w * h * 4);
  for (let i = 0; i < w * h; i++) {
    const o = i * 4;
    const a = px[o + 3];
    const bg = background(i % w, (i / w) | 0);
    for (let c = 0; c < 3; c++) {
      const v = px[o + c] + bg[c] * (1 - clamp01(a));
      out[o + c] = Math.round(clamp01(v) * 255);
    }
    out[o + 3] = 255;
  }
  return out;
}

// ------------------------------------------------------------------ 场景
// 内容：16px 棋盘 + 轻微渐变，这样「内容被抹开」和「内容变透明」肉眼可区分
function contentColor(x, y) {
  const checker = (((x / 16) | 0) + ((y / 16) | 0)) & 1;
  const g = 0.25 + 0.55 * (x / 640);
  return checker
    ? [0.95, 0.62 * (0.6 + 0.4 * g) + 0.05, 0.25]
    : [0.12, 0.55 * (0.4 + 0.6 * g) + 0.1, 0.85];
}

// 带羽化的矩形蒙版
function rectMask(x, y, rect, feather) {
  const [rx, ry, rw, rh] = rect;
  const dx = Math.min(x - rx, rx + rw - x);
  const dy = Math.min(y - ry, ry + rh - y);
  const d = Math.min(dx, dy); // 内部 > 0
  if (d >= 0) return 1;
  return smoothstep(1 + d / Math.max(feather, 1e-6));
}

function ellipseMask(x, y, cx, cy, rx, ry, feather) {
  const nx = (x - cx) / rx;
  const ny = (y - cy) / ry;
  const d = 1 - Math.sqrt(nx * nx + ny * ny); // 内部 > 0
  const band = feather / Math.max(rx, ry);
  return smoothstep(1 + d / Math.max(band, 1e-6));
}

function makeScene(w, h, maskFn, opts = {}) {
  const px = new Float32Array(w * h * 4); // 图层内容 × 蒙版，预乘
  const mask = new Float32Array(w * h);
  const plain = new Float32Array(w * h * 4); // 未乘蒙版的图层内容
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = y * w + x;
      const o = i * 4;
      const c = contentColor(x + (opts.shift || 0), y);
      const m = maskFn(x, y);
      mask[i] = m;
      for (let k = 0; k < 3; k++) {
        plain[o + k] = c[k];
        px[o + k] = c[k] * m;
      }
      plain[o + 3] = 1;
      px[o + 3] = m;
    }
  }
  return { px, mask, plain };
}

// ------------------------------------------------------------------ 假宿主
async function loadWasm(file) {
  const bytes = fs.readFileSync(file);
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const ex = instance.exports;
  if (!ex.memory) throw new Error('wasm 没有导出 memory');
  return ex;
}

function renderFrame(ex, w, h, params, px, masks = null) {
  const nparams = params.length;
  const masksLen = masks ? masks.length : 0;
  const base = ex.ec_alloc(nparams * 8 + w * h * 16 + masksLen * 8);
  if (!base) throw new Error('ec_alloc 返回 0');
  // 参数是 f64（每个 8 字节），像素是 f32（预乘 RGBA），两者在 base 里先后摆放
  new Float64Array(ex.memory.buffer).set(params, base / 8);
  let f32 = new Float32Array(ex.memory.buffer);
  const pixPtr = base + nparams * 8;
  f32.set(px, pixPtr / 4);
  if (ex.ec_set_masks) {
    if (masks && masksLen > 0) {
      const masksPtr = pixPtr + w * h * 16;
      new Float64Array(ex.memory.buffer).set(masks, masksPtr / 8);
      ex.ec_set_masks(masksPtr, masksLen);
    } else {
      ex.ec_set_masks(0, 0);
    }
  }
  const rc = ex.ec_render(pixPtr, w, h, base, nparams, 0, 1);
  f32 = new Float32Array(ex.memory.buffer); // ec_render 可能 grow 过内存
  const out = f32.slice(pixPtr / 4, pixPtr / 4 + w * h * 4);
  return { rc, out };
}

// ------------------------------------------------------------------ 参考：老做法（模糊 + 蒙版羽化）
function boxBlur(px, w, h, radius) {
  if (radius <= 0) return Float32Array.from(px);
  const r = Math.round(radius);
  const tmp = new Float32Array(px.length);
  const out = new Float32Array(px.length);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const o = (y * w + x) * 4;
      const x0 = Math.max(0, x - r);
      const x1 = Math.min(w - 1, x + r);
      const n = x1 - x0 + 1;
      for (let c = 0; c < 4; c++) {
        let s = 0;
        for (let xx = x0; xx <= x1; xx++) s += px[(y * w + xx) * 4 + c];
        tmp[o + c] = s / n;
      }
    }
  }
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const o = (y * w + x) * 4;
      const y0 = Math.max(0, y - r);
      const y1 = Math.min(h - 1, y + r);
      const n = y1 - y0 + 1;
      for (let c = 0; c < 4; c++) {
        let s = 0;
        for (let yy = y0; yy <= y1; yy++) s += tmp[(yy * w + x) * 4 + c];
        out[o + c] = s / n;
      }
    }
  }
  return out;
}

// 老做法：整层内容模糊 → 再乘蒙版 alpha（边缘只剩不透明度渐变）
function naiveMaskBlur(scene, w, h, radius) {
  const blurred = boxBlur(scene.plain, w, h, radius);
  const out = new Float32Array(w * h * 4);
  for (let i = 0; i < w * h; i++) {
    const o = i * 4;
    const m = scene.mask[i];
    out[o] = blurred[o] * m;
    out[o + 1] = blurred[o + 1] * m;
    out[o + 2] = blurred[o + 2] * m;
    out[o + 3] = m;
  }
  return out;
}

// ------------------------------------------------------------------ 统计
function stats(px, w, h, x0, y0, x1, y1) {
  let maxA = 0;
  let minA = 1;
  let bad = 0;
  for (let y = y0; y < y1; y++) {
    for (let x = x0; x < x1; x++) {
      const o = (y * w + x) * 4;
      const a = px[o + 3];
      maxA = Math.max(maxA, a);
      minA = Math.min(minA, a);
      if (a < -1e-5 || a > 1.0001) bad++;
      for (let c = 0; c < 3; c++) if (px[o + c] < -1e-5) bad++;
    }
  }
  return { maxA, minA, bad };
}

function meanAbsDiff(a, b) {
  let s = 0;
  for (let i = 0; i < a.length; i++) s += Math.abs(a[i] - b[i]);
  return s / a.length;
}

function sheet(images, w, h, cols) {
  const rows = Math.ceil(images.length / cols);
  const sw = w * cols;
  const sh = h * rows;
  const out = Buffer.alloc(sw * sh * 4, 255);
  images.forEach((buf, k) => {
    const cx = (k % cols) * w;
    const cy = Math.floor(k / cols) * h;
    for (let y = 0; y < h; y++) {
      buf.copy(out, ((cy + y) * sw + cx) * 4, y * w * 4, y * w * 4 + w * 4);
    }
  });
  return { buf: out, w: sw, h: sh };
}

// ------------------------------------------------------------------ 主流程
async function main() {
  const wasmArg = process.argv.find((a) => a.startsWith('--wasm='));
  const wasmFile = wasmArg
    ? path.resolve(wasmArg.split('=')[1])
    : path.join(ROOT, 'dist', 'zh-zh', 'mos_blur.wasm');
  if (!fs.existsSync(wasmFile)) {
    console.error(`找不到 ${wasmFile}，先跑 node build.js`);
    process.exit(1);
  }
  fs.mkdirSync(OUT, { recursive: true });

  const ex = await loadWasm(wasmFile);
  const mptr = ex.ec_manifest_ptr();
  const mlen = ex.ec_manifest_len();
  const manifestBytes = Buffer.from(ex.memory.buffer, mptr, mlen);
  const manifest = JSON.parse(manifestBytes.toString('utf8'));
  console.log(`wasm: ${path.relative(ROOT, wasmFile)}  (${fs.statSync(wasmFile).size} bytes)`);
  console.log(`abi:  ec_api_version=${ex.ec_api_version()}  manifest=${mlen} bytes  id=${manifest.id} name=${manifest.name}`);
  console.log(`params: ${manifest.params.map((p) => p.id).join(', ')}`);

  const W = 640;
  const H = 400;
  const RECT = [160, 96, 320, 208];
  const FEATHER = 40;

  const soft = makeScene(W, H, (x, y) => rectMask(x, y, RECT, FEATHER));
  const hard = makeScene(W, H, (x, y) => rectMask(x, y, RECT, 0.0));
  const ellipse = makeScene(W, H, (x, y) => ellipseMask(x, y, 320, 200, 200, 130, 36));

  // 参数顺序：size, feather, curve, basis, quality, source, keep_alpha, mix, expansion, invert
  const P = (o) => [
    o.size ?? 8,
    o.feather ?? 40,
    o.curve ?? 1,
    o.basis ?? 1,
    o.quality ?? 1,
    o.source ?? 0,
    o.keepAlpha ? 1 : 0,
    o.mix ?? 100,
    o.expansion ?? 0,
    o.invert ? 1 : 0,
  ];

  const cases = [
    { name: 'edge_only', scene: soft, params: P({ size: 0, feather: 48, basis: 1 }), note: '只糊边缘（模糊=0）' },
    { name: 'edge_keep', scene: soft, params: P({ size: 0, feather: 48, basis: 1, keepAlpha: true }), note: '只糊边缘 + 保留蒙版不透明度' },
    { name: 'edge_soft', scene: soft, params: P({ size: 0, feather: 48, basis: 0 }), note: '只糊边缘，蒙版渐变基准' },
    { name: 'blur_edge', scene: soft, params: P({ size: 10, feather: 44, basis: 1 }), note: '整层轻模糊 + 边缘加糊' },
    { name: 'alpha_basis', scene: soft, params: P({ size: 10, feather: 44, basis: 0 }), note: '蒙版渐变基准' },
    { name: 'hard_edge', scene: hard, params: P({ size: 6, feather: 40, basis: 1 }), note: '硬边蒙版 + 距边缘基准' },
    { name: 'ellipse', scene: ellipse, params: P({ size: 8, feather: 36, basis: 1 }), note: '椭圆蒙版' },
    { name: 'keep_alpha', scene: soft, params: P({ size: 10, feather: 44, basis: 1, keepAlpha: true }), note: '保留原不透明度（对照）' },
    { name: 'q_fast', scene: soft, params: P({ size: 0, feather: 48, basis: 1, quality: 0 }), note: '质量=快速' },
    { name: 'q_std', scene: soft, params: P({ size: 0, feather: 48, basis: 1, quality: 1 }), note: '质量=标准' },
    { name: 'q_high', scene: soft, params: P({ size: 0, feather: 48, basis: 1, quality: 2 }), note: '质量=高质量' },
  ];

  const images = [];
  for (const c of cases) {
    const t0 = Date.now();
    const { rc, out } = renderFrame(ex, W, H, c.params, c.scene.px);
    const ms = Date.now() - t0;
    if (rc !== 0) throw new Error(`${c.name}: ec_render 返回 ${rc}`);
    const png = composite(out, W, H);
    writePng(path.join(OUT, `${c.name}.png`), W, H, png);
    images.push(png);
    console.log(`  ${c.name.padEnd(12)} ${String(ms).padStart(5)} ms   ${c.note}`);
  }

  // 老做法参考图（同样半径的均匀模糊 + 蒙版羽化）
  const naive = naiveMaskBlur(soft, W, H, 10);
  const naivePng = composite(naive, W, H);
  writePng(path.join(OUT, 'naive_mask.png'), W, H, naivePng);
  images.push(naivePng);
  console.log('  naive_mask   参考图  老做法：均匀模糊 + 蒙版羽化（只降不透明度）');

  const s = sheet(images, W, H, 2);
  writePng(path.join(OUT, 'sheet.png'), s.w, s.h, s.buf);
  console.log(`\n出图：${path.relative(ROOT, OUT)}  (sheet.png = ${images.length} 张 2 列拼版)`);

  // ---------------- 断言 ----------------
  let failed = 0;
  const check = (ok, label) => {
    console.log(`  ${ok ? 'PASS' : 'FAIL'}  ${label}`);
    if (!ok) failed++;
  };

  console.log('\n断言：');
  const { out: edgeOnly } = renderFrame(ex, W, H, P({ size: 0, feather: 48, basis: 1 }), soft.px);
  const inner = stats(edgeOnly, W, H, RECT[0] + 70, RECT[1] + 70, RECT[0] + RECT[2] - 70, RECT[1] + RECT[3] - 70);
  check(inner.minA > 0.999, `芯子不透明度保持 1（min=${inner.minA.toFixed(4)}）`);
  check(inner.maxA < 1.0001, `芯子不透明度没有溢出（max=${inner.maxA.toFixed(4)}）`);
  check(inner.bad === 0, '没有负色 / 越界 alpha');

  // 与老做法对比：边缘带里必须明显不同
  const band = stats(naive, W, H, RECT[0] - 20, RECT[1] - 20, RECT[0] + RECT[2] + 20, RECT[1] + RECT[3] + 20);
  const { out: blurEdge } = renderFrame(ex, W, H, P({ size: 0, feather: 48, basis: 1 }), soft.px);
  const diff = meanAbsDiff(blurEdge, naive);
  check(diff > 0.01, `与「均匀模糊 + 蒙版羽化」的差异 ${diff.toFixed(4)} > 0.01（证明不是同一回事）`);
  check(band.bad === 0, '参考图本身合法');

  // 边缘内容真的被抹开：检查羽化带里的边缘像素的 alpha 与老做法不同
  const { out: twice } = renderFrame(ex, W, H, P({ size: 0, feather: 48, basis: 1 }), soft.px);
  check(meanAbsDiff(blurEdge, twice) === 0, '渲染确定性（两次结果逐字节一致）');

  // keep_alpha：alpha 必须和输入完全一致
  const keepScene = soft;
  const { out: keep } = renderFrame(ex, W, H, P({ size: 12, feather: 40, basis: 1, keepAlpha: true }), keepScene.px);
  let maxAlphaErr = 0;
  for (let i = 0; i < W * H; i++) {
    maxAlphaErr = Math.max(maxAlphaErr, Math.abs(keep[i * 4 + 3] - keepScene.px[i * 4 + 3]));
  }
  check(maxAlphaErr < 1e-6, `keep_alpha 时 alpha 原样保留（最大误差 ${maxAlphaErr.toExponential(1)}）`);

  // 纯参数返回码
  const bad = ex.ec_render(0, W, H, 0, 3, 0, 1);
  check(bad === 0 || bad === 1, `参数不足时不崩（返回 ${bad}）`);

  // 测试 ec_set_masks 矢量蒙版路径（模拟调整图层或蒙版模式=无：像素 alpha 全为 1，通过 ec_set_masks 传入矩形蒙版路径）
  check(typeof ex.ec_set_masks === 'function', '导出 ec_set_masks 矢量蒙版钩子');
  const [rx, ry, rw, rh] = RECT;
  const vecMask = [
    1, // mask_count = 1
    1, // closed = true
    0, // inverted = false
    4, // 4 vertices
    rx, ry,
    rx + rw, ry,
    rx + rw, ry + rh,
    rx, ry + rh,
  ];
  // 调整图层输入：soft.plain（alpha 全是 1，没有任何图层透明度裁切）
  // 场景 A：像用户在界面里调的那样：模糊大小 size=48、边缘羽化 feather=0、蒙版扩展=16（硬边分界但蒙版内模糊）
  const { out: vecHard } = renderFrame(
    ex,
    W,
    H,
    P({ size: 48, feather: 0, basis: 1, source: 0, expansion: 16, invert: false }),
    soft.plain,
    vecMask
  );
  // 场景 B：模糊大小 size=48、边缘羽化 feather=48、蒙版扩展=16（带模糊半径羽化过渡）
  const { out: vecRamp } = renderFrame(
    ex,
    W,
    H,
    P({ size: 48, feather: 48, basis: 2, source: 0, expansion: 16, invert: false }),
    soft.plain,
    vecMask
  );
  const { out: vecRampInv } = renderFrame(
    ex,
    W,
    H,
    P({ size: 48, feather: 48, basis: 2, source: 0, expansion: 16, invert: true }),
    soft.plain,
    vecMask
  );
  // 场景 C：模糊大小 size=0 时，即使 feather=48，也不应该有任何模糊（保持原图，不跳变）
  const { out: vecZero } = renderFrame(
    ex,
    W,
    H,
    P({ size: 0, feather: 48, basis: 2, source: 0, expansion: 16, invert: false }),
    soft.plain,
    vecMask
  );
  check(meanAbsDiff(vecZero, soft.plain) < 1e-6, '矢量蒙版（size=0, feather=48）模糊大小为 0 时完全不模糊，无跳变');
  const centerIdx = ((200 * W) + 320) * 4;
  const cornerIdx = ((20 * W) + 20) * 4;
  let hardCenterDiff = 0;
  let hardCornerDiff = 0;
  let centerDiff = 0;
  let cornerDiff = 0;
  let invCornerDiff = 0;
  for (let y = 180; y < 220; y++) {
    for (let x = 300; x < 340; x++) {
      const o = (y * W + x) * 4;
      hardCenterDiff += Math.abs(vecHard[o] - soft.plain[o]);
      centerDiff += Math.abs(vecRamp[o] - soft.plain[o]);
    }
  }
  hardCenterDiff /= (40 * 40);
  centerDiff /= (40 * 40);
  for (let y = 10; y < 30; y++) {
    for (let x = 10; x < 30; x++) {
      const o = (y * W + x) * 4;
      hardCornerDiff += Math.abs(vecHard[o] - soft.plain[o]);
      cornerDiff += Math.abs(vecRamp[o] - soft.plain[o]);
      invCornerDiff += Math.abs(vecRampInv[o] - soft.plain[o]);
    }
  }
  hardCornerDiff /= (20 * 20);
  cornerDiff /= (20 * 20);
  invCornerDiff /= (20 * 20);
  check(hardCenterDiff > 0.05 && hardCornerDiff < 1e-5, `矢量蒙版（size=48, feather=0）内部模糊(${hardCenterDiff.toFixed(4)})、外部清晰(${hardCornerDiff.toFixed(6)})`);
  check(centerDiff > 0.05 && cornerDiff < 1e-5, `矢量蒙版（蒙版模式=无 / 调整图层）内部模糊(${centerDiff.toFixed(4)})、外部清晰(${cornerDiff.toFixed(6)})`);
  check(invCornerDiff > 0.05 && vecRamp[centerIdx + 3] === 1 && vecRamp[cornerIdx + 3] === 1, `反转蒙版生效(${invCornerDiff.toFixed(4)})且全图 Alpha 保持 1 不被裁切`);

  console.log(failed === 0 ? '\n全部通过。' : `\n${failed} 项失败。`);
  if (failed) process.exit(1);
}

main().catch((e) => {
  console.error(e && e.stack ? e.stack : e);
  process.exit(1);
});
