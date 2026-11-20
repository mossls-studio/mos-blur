// SPDX-License-Identifier: AGPL-3.0-or-later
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
    unsafe {
        if ARENA_BASE == 0 {
            let top = mem_bytes();
            ARENA_BASE = top;
            ARENA_CUR = top;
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
    unsafe { ARENA_CUR = want };
    base as i32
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

unsafe fn distance_field(buf: *mut f32, w: usize, h: usize) -> bool {
    // 有没有「边缘」可找：覆盖率低于 0.5 的像素当种子。全是 1（比如效果挂在调整
    // 图层上、蒙版在效果之后才生效）时返回 false，调用方会把整张图当作边缘。
    let mut seeded = false;
    for i in 0..(w * h) {
        let v = *buf.add(i);
        if v < 0.5 {
            seeded = true;
            *buf.add(i) = 0.0;
        } else {
            *buf.add(i) = FAR;
        }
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
    seeded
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
    if n == 0 || n > 16_000_000 {
        return 1;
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
    let quality = p(4) as i32;
    let source = p(5) as i32;
    let keep_alpha = p(6) > 0.5;
    let mix = clamp01(p(7) * 0.01);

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
        // ---- 1. 覆盖率
        for i in 0..n {
            let o = i * 4;
            let av = *px.add(o + 3);
            *tbuf.add(i) = if source == 0 {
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

        // ---- 2. 权重场 t：越靠近蒙版边缘越接近 1（模糊越狠）
        if feather > 0.0 {
            if basis == 1 {
                let seeded = distance_field(tbuf, w, h);
                if seeded {
                    for i in 0..n {
                        let d = *tbuf.add(i);
                        *tbuf.add(i) = ramp(1.0 - d / feather, curve);
                    }
                } else {
                    // 缓冲区里没有蒙版边缘（最典型的例子：效果挂在调整图层上，
                    // 蒙版要到效果之后才生效，宿主交给插件的 alpha 全是 1）。
                    // 这时把整块都当作「边缘」，按 模糊大小 + 边缘羽化 均匀糊一遍，
                    // 蒙版负责框住显示区域 —— 否则 size=0 时会静默什么都不做。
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
        // 只做「清晰 ↔ 大半径」两档混合的话，中间档等于把清晰和糊糊的两张图叠加，
        // 看起来像重影而不是「逐渐变糊」。所以按 taps 多打几档：
        //   u = t * (taps-1)，落在第 k-1 与第 k 档之间，就是一次线性插值。
        // 逐档累计（lerp(acc, blur_k, clamp(u-(k-1),0,1))）与分段线性插值等价。
        for i in 0..n4 {
            *acc.add(i) = *px.add(i);
        }
        blur_inplace(acc, w, h, size, passes, pre);

        if feather > 0.0 && taps >= 2 {
            let steps = (taps - 1) as f32;
            for k in 1..taps {
                let add = feather * (k as f32) / steps;
                for i in 0..n4 {
                    *tmp.add(i) = *px.add(i);
                }
                blur_inplace(tmp, w, h, size + add, passes, pre);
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
