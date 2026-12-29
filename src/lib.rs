// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS
//
// mos_blur —— 蒙版影响力模糊（EffectCraft 像素效果，WebAssembly ABI 1）
//
// 宿主交给我们的是「这一图层已经乘过蒙版」的预乘 RGBA f32 缓冲区。
//
// 普通做法是：把整层内容按同一个半径模糊，再用蒙版框选。蒙版羽化只是把
// alpha（不透明度）一路降下去，边缘的内容本身没有被模糊处理过。
//
// 本效果反过来：蒙版的边缘决定「模糊得有多狠」。
//   1. 从 alpha 反推蒙版覆盖率（宿主已经乘过蒙版，alpha 就是覆盖率）；
//   2. 按「离蒙版边缘有多近」算一条 0..1 的权重场 t；
//   3. 分别按 r = size 和 r = size + feather 做两次**真实的重采样模糊**，
//      再按 t 交叉淡化 —— 边缘拿到大半径的真模糊，芯子保持清晰；
//   4. 默认保留蒙版原来的不透明度：羽化带里变糊的是**内容**，不是透明度。
//
// 因为模糊是真实重采样（对预乘 RGBA 做归一化卷积），边缘处的内容会真的
// 被周围内容抹开、混匀，而不是「清晰内容 × 越来越小的 alpha」。

#![no_std]

use core::arch::wasm32;
use core::panic::PanicInfo;

const PAGE: usize = 65536;
const EPS: f32 = 1.0e-6;

// build.js 把当前语言组合的 manifest JSON 写进 build/manifest.<variant>.json，
// 用 MOS_MANIFEST_FILE 指过来；字节被静态链接进 wasm 的只读数据段。
static MANIFEST: &[u8] = include_bytes!(env!("MOS_MANIFEST_FILE"));

#[panic_handler]
fn on_panic(_: &PanicInfo) -> ! {
    unsafe { wasm32::unreachable() }
}

// ---------------------------------------------------------------- 线性内存

static mut ARENA_BASE: usize = 0;
static mut ARENA_CUR: usize = 0;
static mut MASKS_PTR: usize = 0;
static mut MASKS_LEN: usize = 0;

#[inline]
fn mem_bytes() -> usize {
    wasm32::memory_size(0) * PAGE
}

/// 把线性内存扩到至少 `end` 字节。
fn grow_to(end: usize) -> bool {
    let size = mem_bytes();
    if size >= end {
        return true;
    }
    let pages = (end - size + PAGE - 1) / PAGE;
    if wasm32::memory_grow(0, pages) == usize::MAX {
        return false;
    }
    mem_bytes() >= end
}

/// 竞技场起点：首次调用时取「初始线性内存的末端」。
/// wasm-ld 把栈放在初始内存顶部并从那里往下长，所以它上方永远是空的。
fn arena_base() -> usize {
    // 预留 100 KB 栈空间（wasm-ld 默认将 __stack_pointer 设在初始 1 页 = 64 KB 处，
    // 但大缓冲区的临时切片等局部变量最好完全不与 arena 重叠；从第 4 页 = 256 KB 起步绝对安全）。
    const MIN_ARENA_BASE: usize = 4 * PAGE;
    unsafe {
        if ARENA_BASE == 0 {
            let top = mem_bytes();
            let base = if top < MIN_ARENA_BASE { MIN_ARENA_BASE } else { top };
            ARENA_BASE = base;
            ARENA_CUR = base;
        }
        ARENA_BASE
    }
}

fn arena_alloc(bytes: usize) -> *mut u8 {
    if bytes == 0 {
        return core::ptr::null_mut();
    }
    let start = (unsafe { ARENA_CUR } + 15) & !15usize;
    let end = start + bytes;
    if !grow_to(end) {
        return core::ptr::null_mut();
    }
    unsafe { ARENA_CUR = end };
    start as *mut u8
}

/// 宿主每帧调用一次：`ec_alloc(nparams*8 + w*h*16)`。
/// 我们永远把同一块竞技场起点交回去，游标重置到宿主区之后；
/// 于是上一帧的临时缓冲被本帧覆盖，既不泄漏也不再重复扩容。
#[no_mangle]
pub extern "C" fn ec_alloc(n: i32) -> i32 {
    let base = arena_base();
    let want = base + align16(n.max(16) as usize);
    if !grow_to(want) {
        return 0;
    }
    unsafe {
        ARENA_CUR = want;
        MASKS_PTR = 0;
        MASKS_LEN = 0;
    }
    base as i32
}

/// 宿主在 `ec_render` 前可选调用的蒙版路径注入钩子：
/// `ptr` 指向 `[mask_count, (closed, inverted, n_pts, x0, y0, …), …]` 的 `f64` 数组（已换算到 buffer 像素坐标）。
#[no_mangle]
pub extern "C" fn ec_set_masks(ptr: i32, len: i32) {
    unsafe {
        if ptr > 0 && len > 0 {
            MASKS_PTR = ptr as usize;
            MASKS_LEN = len as usize;
        } else {
            MASKS_PTR = 0;
            MASKS_LEN = 0;
        }
    }
}

// ---------------------------------------------------------------- 小工具

#[inline]
fn align16(v: usize) -> usize {
    (v + 15) & !15usize
}

#[inline]
fn minf(a: f32, b: f32) -> f32 {
    if a < b {
        a
    } else {
        b
    }
}

#[inline]
fn maxf(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

#[inline]
fn clamp01(v: f32) -> f32 {
    maxf(0.0, minf(1.0, v))
}

/// 有限的非负数；NaN / 负数一律归零。
#[inline]
fn sanitize(v: f32) -> f32 {
    if v > 0.0 {
        v
    } else {
        0.0
    }
}

/// 渐变曲线：把 0..1 的权重重映射成同样 0..1 的权重。
#[inline]
fn ramp(p: f32, kind: i32) -> f32 {
    let p = clamp01(p);
    match kind {
        1 => p * p * (3.0 - 2.0 * p),     // 平滑
        2 => p * p,                       // 缓入
        3 => 1.0 - (1.0 - p) * (1.0 - p), // 缓出
        _ => p,                           // 线性
    }
}

// ---------------------------------------------------------------- 导出

#[no_mangle]
pub extern "C" fn ec_api_version() -> i32 {
    1
}

#[no_mangle]
pub extern "C" fn ec_manifest_ptr() -> i32 {
    MANIFEST.as_ptr() as i32
}

#[no_mangle]
pub extern "C" fn ec_manifest_len() -> i32 {
    MANIFEST.len() as i32
}

// ---------------------------------------------------------------- 模糊
//
// 盒式模糊 + 累积和：半径是浮点，窗口边界落在两个整数之间时按小数位置
// 线性插值取累积值，所以半径连续变化时输出也连续，不会出现取整台阶。
// 先横后纵，两趟都在原缓冲里就地完成（累积和本身已经保存了原始数据）。

#[inline]
unsafe fn cdf(pre: *const f32, t: f32, len: usize) -> f32 {
    if t <= 0.0 {
        return *pre;
    }
    let lf = len as f32;
    if t >= lf {
        return *pre.add(len);
    }
    let k = t as usize;
    let f = t - (k as f32);
    let a = *pre.add(k);
    let b = *pre.add(k + 1);
    a + (b - a) * f
}

unsafe fn blur_h(pix: *mut f32, w: usize, h: usize, r: f32, pre: *mut f32) {
    let stride = w + 1;
    let wf = w as f32;
    for y in 0..h {
        let row = y * w;
        for c in 0..4 {
            *pre.add(c * stride) = 0.0;
        }
        for x in 0..w {
            let s = (row + x) * 4;
            for c in 0..4 {
                let p = pre.add(c * stride);
                *p.add(x + 1) = *p.add(x) + *pix.add(s + c);
            }
        }
        for x in 0..w {
            let xf = x as f32;
            let lo = maxf(0.0, xf - r);
            let hi = minf(wf, xf + r + 1.0);
            let cnt = hi - lo;
            let inv = if cnt > EPS { 1.0 / cnt } else { 0.0 };
            let s = (row + x) * 4;
            for c in 0..4 {
                let p = pre.add(c * stride);
                let sum = cdf(p, hi, w) - cdf(p, lo, w);
                *pix.add(s + c) = sum * inv;
            }
        }
    }
}

unsafe fn blur_v(pix: *mut f32, w: usize, h: usize, r: f32, pre: *mut f32) {
    let stride = h + 1;
    let hf = h as f32;
    for x in 0..w {
        for c in 0..4 {
            *pre.add(c * stride) = 0.0;
        }
        for y in 0..h {
            let s = (y * w + x) * 4;
            for c in 0..4 {
                let p = pre.add(c * stride);
                *p.add(y + 1) = *p.add(y) + *pix.add(s + c);
            }
        }
        for y in 0..h {
            let yf = y as f32;
            let lo = maxf(0.0, yf - r);
            let hi = minf(hf, yf + r + 1.0);
            let cnt = hi - lo;
            let inv = if cnt > EPS { 1.0 / cnt } else { 0.0 };
            let s = (y * w + x) * 4;
            for c in 0..4 {
                let p = pre.add(c * stride);
                let sum = cdf(p, hi, h) - cdf(p, lo, h);
                *pix.add(s + c) = sum * inv;
            }
        }
    }
}

/// 就地模糊。`passes` 趟盒式滤波可以互相叠成三角/更接近高斯的核，
/// 每趟半径按 1/sqrt(passes) 折算，保持总支持范围不变。
unsafe fn blur_inplace(pix: *mut f32, w: usize, h: usize, radius: f32, passes: usize, pre: *mut f32) {
    if radius <= 0.0 {
        return;
    }
    let passes = if passes < 1 { 1 } else { passes };
    let r = if passes == 1 {
        radius
    } else {
        radius / 1.414_213_6
    };
    for _ in 0..passes {
        blur_h(pix, w, h, r, pre);
        blur_v(pix, w, h, r, pre);
    }
}

// ---------------------------------------------------------------- 距离场
//
// 「距边缘」基准要知道每个像素离蒙版 0.5 等值线有多远，
// 用倒角距离（chamfer）两趟扫描近似欧氏距离，O(n)。

const FAR: f32 = 1.0e9;
const D1: f32 = 1.0;
const D2: f32 = 1.414_213_6;

/// 判断点 `(px, py)` 是否在多段线顶点数组 `pts`（长度 `n_pts * 2`）内部（奇偶绕数法）。
#[inline]
unsafe fn point_in_poly(pts: *const f64, n_pts: usize, px: f32, py: f32) -> bool {
    let mut inside = false;
    let mut j = n_pts - 1;
    let mut i = 0;
    while i < n_pts {
        let xi = *pts.add(i * 2) as f32;
        let yi = *pts.add(i * 2 + 1) as f32;
        let xj = *pts.add(j * 2) as f32;
        let yj = *pts.add(j * 2 + 1) as f32;
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
        i += 1;
    }
    inside
}

/// 若宿主通过 `ec_set_masks` 传入了至少一条有效闭合蒙版路径（含模式为「无」的蒙版），
/// 将所有蒙版的并集光栅化到 `buf`（蒙版内 = 1.0，蒙版外 = 0.0）并返回 `true`。
unsafe fn rasterize_mask_paths(buf: *mut f32, w: usize, h: usize) -> bool {
    if MASKS_PTR == 0 || MASKS_LEN < 10 {
        return false;
    }
    let raw = MASKS_PTR as *const f64;
    let count = (*raw) as usize;
    if count == 0 {
        return false;
    }
    // 先校验是否存在至少一条 >= 3 顶点的蒙版
    let mut pos = 1usize;
    let mut valid_masks = 0usize;
    let mut m = 0usize;
    while m < count && pos + 3 <= MASKS_LEN {
        let n_pts = (*raw.add(pos + 2)) as usize;
        pos += 3;
        if n_pts >= 3 && pos + n_pts * 2 <= MASKS_LEN {
            valid_masks += 1;
        }
        pos += n_pts * 2;
        m += 1;
    }
    if valid_masks == 0 {
        return false;
    }
    for y in 0..h {
        let py = y as f32 + 0.5;
        let row = y * w;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let mut hit = false;
            let mut p = 1usize;
            let mut k = 0usize;
            while k < count && p + 3 <= MASKS_LEN {
                let inv = *raw.add(p + 1) > 0.5;
                let n_pts = (*raw.add(p + 2)) as usize;
                p += 3;
                if n_pts >= 3 && p + n_pts * 2 <= MASKS_LEN {
                    let inside = point_in_poly(raw.add(p), n_pts, px, py);
                    if inside != inv {
                        hit = true;
                        break;
                    }
                }
                p += n_pts * 2;
                k += 1;
            }
            *buf.add(row + x) = if hit { 1.0 } else { 0.0 };
        }
    }
    true
}

/// 单向倒角距离场：`buf` 中 `< 0.5` 的像素距离为 0，`>= 0.5` 的像素算出到最近 `< 0.5` 像素的欧氏近似距离。
/// 若全图无种子或全为种子则返回 `false`。
unsafe fn chamfer_pass(buf: *mut f32, w: usize, h: usize, seed_below_half: bool) -> bool {
    let mut has_seed = false;
    let mut has_non_seed = false;
    for i in 0..(w * h) {
        let v = *buf.add(i);
        let is_seed = if seed_below_half { v < 0.5 } else { v >= 0.5 };
        if is_seed {
            has_seed = true;
            *buf.add(i) = 0.0;
        } else {
            has_non_seed = true;
            *buf.add(i) = FAR;
        }
    }
    if !has_seed || !has_non_seed {
        return false;
    }
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut d = *buf.add(i);
            if x > 0 {
                d = minf(d, *buf.add(i - 1) + D1);
            }
            if y > 0 {
                d = minf(d, *buf.add(i - w) + D1);
                if x > 0 {
                    d = minf(d, *buf.add(i - w - 1) + D2);
                }
                if x + 1 < w {
                    d = minf(d, *buf.add(i - w + 1) + D2);
                }
            }
            *buf.add(i) = d;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut d = *buf.add(i);
            if x + 1 < w {
                d = minf(d, *buf.add(i + 1) + D1);
            }
            if y + 1 < h {
                d = minf(d, *buf.add(i + w) + D1);
                if x + 1 < w {
                    d = minf(d, *buf.add(i + w + 1) + D2);
                }
                if x > 0 {
                    d = minf(d, *buf.add(i + w - 1) + D2);
                }
            }
            *buf.add(i) = d;
        }
    }
    true
}

unsafe fn distance_field(buf: *mut f32, w: usize, h: usize) -> bool {
    chamfer_pass(buf, w, h, true)
}

/// 有符号距离场（Signed Distance Field）：
/// 输入 `buf` 为 0..1 覆盖率（`>= 0.5` 为蒙版内，`< 0.5` 为蒙版外），`tmp` 为临时单通道缓冲。
/// 输出写回 `buf`：蒙版内为正距离（离边界多远），蒙版外为负距离（离边界多远）。
unsafe fn signed_distance_field(buf: *mut f32, tmp: *mut f32, w: usize, h: usize) -> bool {
    let n = w * h;
    for i in 0..n {
        *tmp.add(i) = *buf.add(i);
    }
    if !chamfer_pass(buf, w, h, true) {
        return false;
    }
    if !chamfer_pass(tmp, w, h, false) {
        return false;
    }
    for i in 0..n {
        let d_in = *buf.add(i);
        let d_out = *tmp.add(i);
        *buf.add(i) = if d_in > 0.0 { d_in - 0.5 } else { -(d_out - 0.5) };
    }
    true
}

// ---------------------------------------------------------------- 渲染

#[no_mangle]
pub extern "C" fn ec_render(
    pixels: i32,
    width: i32,
    height: i32,
    params: i32,
    nparams: i32,
    _time: f64,
    scale: f64,
) -> i32 {
    if width <= 0 || height <= 0 || pixels == 0 {
        return 0;
    }
    if nparams < 8 {
        return 1;
    }
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if n == 0 || n > 64_000_000 {
        return 0;
    }

    let px = pixels as *mut f32;
    let prm = params as *const f64;
    let p = |i: usize| -> f32 {
        let v = unsafe { *prm.add(i) };
        if v.is_finite() {
            v as f32
        } else {
            0.0
        }
    };

    let sc = if scale.is_finite() && scale > 0.0 {
        scale as f32
    } else {
        1.0
    };

    let size = sanitize(p(0)) * sc;
    let feather = sanitize(p(1)) * sc;
    let curve = p(2) as i32;
    let basis = p(3) as i32;
    let source = p(4) as i32;
    let expansion = if nparams >= 6 && p(5).is_finite() { p(5) * sc } else { 0.0 };
    let invert = nparams >= 7 && p(6) > 0.5;
    let quality = if nparams >= 8 { p(7) as i32 } else { 1 };
    let keep_alpha = nparams >= 9 && p(8) > 0.5;
    let mix = if nparams >= 10 { clamp01(p(9) * 0.01) } else { 1.0 };

    if size <= 0.0 && feather <= 0.0 {
        return 0; // 没有模糊，原样返回
    }

    let (passes, taps) = match quality {
        0 => (1usize, 2usize),
        2 => (2, 5),
        _ => (2, 3),
    };

    // 权重场 4B/px、两张 RGBA 中间缓冲 16B/px、累积和 (max(w,h)+1)*16B
    let tbuf = arena_alloc(n * 4) as *mut f32;
    let acc = arena_alloc(n * 16) as *mut f32;
    let tmp = arena_alloc(n * 16) as *mut f32;
    let long = if w > h { w } else { h };
    let pre = arena_alloc((long + 1) * 16) as *mut f32;
    if tbuf.is_null() || acc.is_null() || tmp.is_null() || pre.is_null() {
        return 1;
    }
    let n4 = n * 4;

    unsafe {
        // ---- 1. 覆盖率：source=0 优先使用宿主传来的图层蒙版矢量路径（支持调整图层和模式为「无」的蒙版！）
        let used_vector_masks = source == 0 && rasterize_mask_paths(tbuf, w, h);
        if !used_vector_masks {
            for i in 0..n {
                let o = i * 4;
                let av = *px.add(o + 3);
                *tbuf.add(i) = if source != 1 {
                    clamp01(av)
                } else {
                    let inv = if av > EPS { 1.0 / av } else { 0.0 };
                    clamp01(
                        0.2126 * (*px.add(o) * inv)
                            + 0.7152 * (*px.add(o + 1) * inv)
                            + 0.0722 * (*px.add(o + 2) * inv),
                    )
                };
            }
        }
        if invert {
            for i in 0..n {
                *tbuf.add(i) = 1.0 - *tbuf.add(i);
            }
        }

        // ---- 2. 权重场 t：
        //   - 当存在矢量蒙版路径或选择了 basis == 2（蒙版区域过渡），又或设置了 expansion != 0 时：
        //     用有符号距离场 SDF(x,y) + expansion：
        //     * basis == 1（距边缘）：在偏移后的蒙版边界两侧（或内侧）产生 feather 宽度的边缘模糊带；
        //     * basis == 2 或 used_vector_masks（复合模糊式区域过渡）：蒙版内部 t=1（最大模糊），
        //       向外（及向内，跨度 feather）平滑过渡到 t=0（完全清晰，无半透明图层重影！）。
        if used_vector_masks || basis == 2 || expansion.abs() > EPS {
            let seeded = signed_distance_field(tbuf, tmp, w, h);
            if seeded {
                let f_band = maxf(feather, 1.0);
                for i in 0..n {
                    let sd = *tbuf.add(i) + expansion;
                    let raw_t = if basis == 1 && !used_vector_masks {
                        // 传统「仅距边缘」：只在蒙版内侧边缘一圈模糊
                        if sd >= 0.0 {
                            1.0 - sd / f_band
                        } else {
                            0.0
                        }
                    } else {
                        // 复合模糊式区域过渡：sd > +feather/2 为 1，sd < -feather/2 为 0，中间在 feather 宽度内平滑过渡
                        if feather > EPS {
                            0.5 + sd / feather
                        } else if sd >= 0.0 {
                            1.0
                        } else {
                            0.0
                        }
                    };
                    *tbuf.add(i) = ramp(raw_t, curve);
                }
            } else {
                for i in 0..n {
                    *tbuf.add(i) = 1.0;
                }
            }
        } else if feather > 0.0 {
            if basis == 1 {
                let seeded = distance_field(tbuf, w, h);
                if seeded {
                    for i in 0..n {
                        let d = *tbuf.add(i);
                        *tbuf.add(i) = ramp(1.0 - d / feather, curve);
                    }
                } else {
                    for i in 0..n {
                        *tbuf.add(i) = 1.0;
                    }
                }
            } else {
                for i in 0..n {
                    let c = *tbuf.add(i);
                    *tbuf.add(i) = ramp(1.0 - c, curve);
                }
            }
        } else {
            for i in 0..n {
                *tbuf.add(i) = 0.0;
            }
        }

        // ---- 3. 多档真实模糊，再按权重分段交叉淡化
        //
        // 当存在矢量蒙版（或选择了 basis == 2「蒙版区域过渡」）时：
        //   - `size`（模糊大小）就是蒙版内部的最高模糊半径（0 → size 由 tbuf 权重场控制）；
        //   - `feather`（边缘羽化）专门控制蒙版边缘过渡带的宽度（feather = 0 即硬边模糊分界，feather > 0 即平滑模糊半径羽化过渡）。
        // 当走传统无矢量蒙版且 basis != 2（旧版「整层基础模糊 size + 边缘额外模糊 feather」）时：
        //   - 保持向后兼容：从 `size` 过渡到 `size + feather`。
        let (r_min, r_max) = if used_vector_masks || basis == 2 {
            (0.0f32, size)
        } else {
            (size, size + feather)
        };
        let r_span = r_max - r_min;

        for i in 0..n4 {
            *acc.add(i) = *px.add(i);
        }
        if r_min > EPS {
            blur_inplace(acc, w, h, r_min, passes, pre);
        }

        if r_span > EPS && taps >= 2 {
            let steps = (taps - 1) as f32;
            for k in 1..taps {
                let rad = r_min + r_span * (k as f32) / steps;
                for i in 0..n4 {
                    *tmp.add(i) = *px.add(i);
                }
                blur_inplace(tmp, w, h, rad, passes, pre);
                let from = (k - 1) as f32;
                for i in 0..n {
                    let t = clamp01(*tbuf.add(i) * steps - from);
                    if t <= 0.0 {
                        continue;
                    }
                    let o = i * 4;
                    for c in 0..4 {
                        let a = *acc.add(o + c);
                        *acc.add(o + c) = a + (*tmp.add(o + c) - a) * t;
                    }
                }
            }
        }

        // ---- 4. 合成回宿主缓冲
        for i in 0..n {
            let o = i * 4;
            let oa = *px.add(o + 3);
            let ba = *acc.add(o + 3);
            let mut nr = *acc.add(o);
            let mut ng = *acc.add(o + 1);
            let mut nb = *acc.add(o + 2);
            let mut na = ba;

            if keep_alpha {
                // 保留蒙版原有的不透明度：颜色按原始 alpha 重新归一，
                // 内容依然是真模糊过的，轮廓仍由蒙版决定。
                if oa > EPS {
                    let f = if ba > EPS { oa / ba } else { 0.0 };
                    nr *= f;
                    ng *= f;
                    nb *= f;
                } else {
                    nr = 0.0;
                    ng = 0.0;
                    nb = 0.0;
                }
                na = oa;
            }

            if mix < 1.0 {
                nr = *px.add(o) + (nr - *px.add(o)) * mix;
                ng = *px.add(o + 1) + (ng - *px.add(o + 1)) * mix;
                nb = *px.add(o + 2) + (nb - *px.add(o + 2)) * mix;
                na = oa + (na - oa) * mix;
            }

            // 预乘约束：颜色不能超过 alpha
            if na >= 0.0 {
                nr = maxf(0.0, minf(nr, na));
                ng = maxf(0.0, minf(ng, na));
                nb = maxf(0.0, minf(nb, na));
            } else {
                nr = maxf(0.0, nr);
                ng = maxf(0.0, ng);
                nb = maxf(0.0, nb);
            }
            na = maxf(0.0, na);

            *px.add(o) = nr;
            *px.add(o + 1) = ng;
            *px.add(o + 2) = nb;
            *px.add(o + 3) = na;
        }
    }

    0
}
