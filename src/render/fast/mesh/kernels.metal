// Núcleos de Metal del dibujo de mallas (ADR 0014). Los parámetros son solo
// `uint` y `float`, sin relleno, para que `gpu.rs` los escriba como palabras
// de 32 bits en este mismo orden.
#include <metal_stdlib>
using namespace metal;

struct MeshInfo {
    uint cols, rows, spans, eprow, slab_ep, slab_res, slab_ovw, slab_spans, n_ov;
    uint off_ep, off_res, off_ovbits, off_ovkeys, off_ovraw, off_x, off_y, off_c;
};

struct GeomInfo {
    uint mesh;
    float a, b, c, d, e, f;
};

struct ShadeInfo {
    uint geom;
    float alpha;
    uint blend;
    uint has_mask;
    uint mask_geom;
    float mask_alpha;
    uint mask_bbox;
    float bx0, by0, bx1, by1;
    float ia, ib, ic, id, ie, iff;
};

struct RasterParams {
    MeshInfo mesh;
    GeomInfo geom;
    uint width, height, samples;
};

struct ShadeParams {
    uint width, height, samples, count;
    MeshInfo meshes[4];
    GeomInfo geoms[4];
    ShadeInfo shades[8];
};

struct Raw {
    int x, y, r, g, b;
};

inline uint u16be(device const uchar *p) {
    return (uint(p[0]) << 8) | uint(p[1]);
}

inline Raw unpack(device const uchar *p) {
    return Raw{int(u16be(p)), int(u16be(p + 2)), int(p[4]), int(p[5]), int(p[6])};
}

// Vértice crudo `(row, col)` del almacén compacto: extremos de tramo,
// interpolación lineal más residuo, o los siete vértices en bruto del tramo.
inline Raw raw_at(device const uchar *d, constant MeshInfo &m, uint row, uint col) {
    uint slab = row >> 6, lr = row & 63u;
    device const uchar *ep = d + m.off_ep + slab * m.slab_ep + lr * m.eprow * 7u;
    uint full_end = m.spans * 8u;
    if (col >= full_end) {
        return unpack(ep + (m.spans + col - full_end) * 7u);
    }
    uint k = col & 7u, sp = col >> 3;
    if (k == 0u) {
        return unpack(ep + sp * 7u);
    }
    uint sis = lr * m.spans + sp;
    device const uint *bits = (device const uint *)(d + m.off_ovbits);
    if ((bits[slab * m.slab_ovw + (sis >> 5)] >> (sis & 31u)) & 1u) {
        device const uint *keys = (device const uint *)(d + m.off_ovkeys);
        uint key = slab * m.slab_spans + sis;
        uint lo = 0u, hi = m.n_ov;
        while (lo < hi) {
            uint mid = (lo + hi) >> 1;
            if (keys[mid] < key) {
                lo = mid + 1u;
            } else {
                hi = mid;
            }
        }
        return unpack(d + m.off_ovraw + lo * 49u + (k - 1u) * 7u);
    }
    Raw v0 = unpack(ep + sp * 7u), v1 = unpack(ep + (sp + 1u) * 7u);
    device const ushort *rp = (device const ushort *)(d + m.off_res);
    uint p = uint(rp[slab * m.slab_res + sis * 7u + (k - 1u)]);
    int ki = int(k);
    Raw o;
    o.x = (v0.x + ((ki * (v1.x - v0.x)) >> 3) + (int(p & 31u) - 16)) & 0xffff;
    o.y = (v0.y + ((ki * (v1.y - v0.y)) >> 3) + (int((p >> 5) & 31u) - 16)) & 0xffff;
    o.r = (v0.r + ((ki * (v1.r - v0.r)) >> 3) + (int((p >> 10) & 3u) - 2)) & 0xff;
    o.g = (v0.g + ((ki * (v1.g - v0.g)) >> 3) + (int((p >> 12) & 3u) - 2)) & 0xff;
    o.b = (v0.b + ((ki * (v1.b - v0.b)) >> 3) + (int((p >> 14) & 3u) - 2)) & 0xff;
    return o;
}

inline float2 pos_of(device const uchar *d, constant MeshInfo &m, constant GeomInfo &g, Raw v) {
    float xv = ((device const float *)(d + m.off_x))[v.x];
    float yv = ((device const float *)(d + m.off_y))[v.y];
    return float2(g.a * xv + g.c * yv + g.e, g.b * xv + g.d * yv + g.f);
}

inline float3 color_of(device const uchar *d, constant MeshInfo &m, Raw v) {
    device const uchar *c = d + m.off_c;
    return float3(float(c[v.r]), float(c[256 + v.g]), float(c[512 + v.b]));
}

kernel void fill(device uint *p [[buffer(0)]], uint tid [[thread_position_in_grid]]) {
    p[tid] = 0u;
}

// Cada hilo recorre un tramo de hasta ocho celdas de una fila de celdas.
// La visibilidad de cada muestra es el mayor índice de triángulo que la cubre.
// Extremos en x del triángulo dentro de la banda de píxeles `y..y + 1`.
inline float2 band_span(float2 A, float2 B, float2 C, float y) {
    float lo = INFINITY, hi = -INFINITY;
    float2 p[3] = {A, B, C};
    for (uint e = 0; e < 3; e++) {
        float2 u = p[e], v = p[(e + 1) % 3];
        if (u.y > v.y) {
            float2 t = u;
            u = v;
            v = t;
        }
        float y0 = max(u.y, y), y1 = min(v.y, y + 1.0f);
        if (y0 > y1) {
            continue;
        }
        float dy = v.y - u.y;
        float x0 = dy > 0.0f ? u.x + (y0 - u.y) * (v.x - u.x) / dy : u.x;
        float x1 = dy > 0.0f ? u.x + (y1 - u.y) * (v.x - u.x) / dy : v.x;
        lo = min(lo, min(x0, x1));
        hi = max(hi, max(x0, x1));
    }
    return float2(lo, hi);
}

// Patrón R2 de las muestras de cada píxel (las primeras `SAMPLES`).
constant float2 R2[32] = {
    float2(0.254877666f, 0.069840291f),
    float2(0.009755332f, 0.639680582f),
    float2(0.764632999f, 0.209520873f),
    float2(0.519510665f, 0.779361164f),
    float2(0.274388331f, 0.349201455f),
    float2(0.029265997f, 0.919041746f),
    float2(0.784143664f, 0.488882037f),
    float2(0.539021330f, 0.058722328f),
    float2(0.293898996f, 0.628562619f),
    float2(0.048776662f, 0.198402910f),
    float2(0.803654329f, 0.768243201f),
    float2(0.558531995f, 0.338083492f),
    float2(0.313409661f, 0.907923783f),
    float2(0.068287327f, 0.477764074f),
    float2(0.823164994f, 0.047604365f),
    float2(0.578042660f, 0.617444656f),
    float2(0.332920326f, 0.187284947f),
    float2(0.087797992f, 0.757125238f),
    float2(0.842675659f, 0.326965529f),
    float2(0.597553325f, 0.896805820f),
    float2(0.352430991f, 0.466646111f),
    float2(0.107308657f, 0.036486402f),
    float2(0.862186324f, 0.606326693f),
    float2(0.617063990f, 0.176166984f),
    float2(0.371941656f, 0.746007275f),
    float2(0.126819322f, 0.315847566f),
    float2(0.881696989f, 0.885687857f),
    float2(0.636574655f, 0.455528148f),
    float2(0.391452321f, 0.025368439f),
    float2(0.146329987f, 0.595208730f),
    float2(0.901207654f, 0.165049021f),
    float2(0.656085320f, 0.734889312f)};

inline void triangle(float2 A, float2 B, float2 C, uint key, device atomic_uint *vis,
                     constant RasterParams &P, constant float2 *offs,
                     device atomic_uint *flags) {
    float d = (B.x - A.x) * (C.y - A.y) - (B.y - A.y) * (C.x - A.x);
    if (d == 0.0f) {
        return;
    }
    float minx = min(A.x, min(B.x, C.x)), maxx = max(A.x, max(B.x, C.x));
    float miny = min(A.y, min(B.y, C.y)), maxy = max(A.y, max(B.y, C.y));
    float w = float(P.width), h = float(P.height);
    if (maxx < 0.0f || minx >= w || maxy < 0.0f || miny >= h) {
        return;
    }
    if (abs(d) > 1048576.0f) {
        atomic_store_explicit(flags, 1u, memory_order_relaxed);
        return;
    }
    int py0 = int(max(floor(miny), 0.0f)), py1 = int(min(floor(maxy), h - 1.0f));
    int bx0 = int(max(floor(minx), 0.0f)), bx1 = int(min(floor(maxx), w - 1.0f));
    float sg = d > 0.0f ? 1.0f : -1.0f;
    float3 gx = float3(B.y - C.y, C.y - A.y, A.y - B.y) * sg;
    float3 gy = float3(C.x - B.x, A.x - C.x, B.x - A.x) * sg;
    float3 best = max(gx, 0.0f) + max(gy, 0.0f);
    for (int py = py0; py <= py1; py++) {
        int px0 = bx0, px1 = bx1;
        if (py1 - py0 >= 2 || bx1 - bx0 >= 2) {
            float2 span = band_span(A, B, C, float(py));
            px0 = max(bx0, int(floor(span.x - 0.001f)));
            px1 = min(bx1, int(floor(span.y + 0.001f)));
        }
        for (int px = px0; px <= px1; px++) {
            float2 p = float2(float(px), float(py));
            float3 e = float3((B.x - p.x) * (C.y - p.y) - (B.y - p.y) * (C.x - p.x),
                              (C.x - p.x) * (A.y - p.y) - (C.y - p.y) * (A.x - p.x),
                              (A.x - p.x) * (B.y - p.y) - (A.y - p.y) * (B.x - p.x)) * sg;
            if (any(e + best < 0.0f)) {
                continue;
            }
            device atomic_uint *cell = vis + (uint(py) * P.width + uint(px)) * SAMPLES;
            device const uint4 *seen = (device const uint4 *)cell;
            uint4 lowest = seen[0];
            for (uint q = 1; q < SAMPLES / 4u; q++) {
                lowest = min(lowest, seen[q]);
            }
            if (min(min(lowest.x, lowest.y), min(lowest.z, lowest.w)) > key) {
                continue;
            }
#pragma unroll
            for (uint k = 0; k < SAMPLES; k++) {
                float2 o = R2[k];
                float3 l = e + gx * o.x + gy * o.y;
                if (l.x >= 0.0f && l.y >= 0.0f && l.z >= 0.0f) {
                    atomic_fetch_max_explicit(cell + k, key, memory_order_relaxed);
                }
            }
        }
    }
}

kernel void raster(device const uchar *d [[buffer(0)]], device atomic_uint *vis [[buffer(1)]],
                   device atomic_uint *flags [[buffer(2)]],
                   constant RasterParams &P [[buffer(3)]], constant float2 *offs [[buffer(4)]],
                   uint tid [[thread_position_in_grid]]) {
    constant MeshInfo &m = P.mesh;
    uint cells_x = m.cols - 1u;
    uint strips = (cells_x + 7u) >> 3;
    uint last = (m.rows - 1u) * strips;
    if (tid >= last) {
        return;
    }
    tid = last - 1u - tid;
    uint row = tid / strips, strip = tid - row * strips;
    uint c0 = strip * 8u;
    uint n = min(8u, cells_x - c0);
    float2 top[9], bot[9];
    for (uint i = 0; i <= n; i++) {
        top[i] = pos_of(d, m, P.geom, raw_at(d, m, row, c0 + i));
        bot[i] = pos_of(d, m, P.geom, raw_at(d, m, row + 1u, c0 + i));
    }
    for (uint i = 0; i < n; i++) {
        uint key = (row * cells_x + c0 + i) * 2u + 1u;
        triangle(top[i], bot[i], top[i + 1], key, vis, P, offs, flags);
        triangle(bot[i], top[i + 1], bot[i + 1], key + 1u, vis, P, offs, flags);
    }
}

struct TriCache {
    uint key;
    float2 a, b, c;
    float inv;
    float3 ca, cb, cc;
};

struct Bufs {
    device const uchar *d[4];
    device const uint *v[4];
    thread TriCache *cache;
};

// Color de la malla `g` en la muestra `s` según el triángulo visible.
inline bool geom_color(constant ShadeParams &P, thread const Bufs &B, uint g, uint idx,
                       float2 s, thread float3 &out) {
    uint key = B.v[g][idx];
    if (key == 0u) {
        return false;
    }
    thread TriCache &t = B.cache[g];
    if (t.key != key) {
        constant GeomInfo &gi = P.geoms[g];
        constant MeshInfo &m = P.meshes[gi.mesh];
        device const uchar *d = B.d[gi.mesh];
        uint tri = key - 1u, cell = tri >> 1, cells_x = m.cols - 1u;
        uint cy = cell / cells_x, cx = cell - cy * cells_x;
        Raw ra, rb, rc;
        if (tri & 1u) {
            ra = raw_at(d, m, cy + 1u, cx);
            rb = raw_at(d, m, cy, cx + 1u);
            rc = raw_at(d, m, cy + 1u, cx + 1u);
        } else {
            ra = raw_at(d, m, cy, cx);
            rb = raw_at(d, m, cy + 1u, cx);
            rc = raw_at(d, m, cy, cx + 1u);
        }
        t.key = key;
        t.a = pos_of(d, m, gi, ra);
        t.b = pos_of(d, m, gi, rb);
        t.c = pos_of(d, m, gi, rc);
        float det = (t.b.x - t.a.x) * (t.c.y - t.a.y) - (t.b.y - t.a.y) * (t.c.x - t.a.x);
        t.inv = det == 0.0f ? 0.0f : 1.0f / det;
        t.ca = color_of(d, m, ra);
        t.cb = color_of(d, m, rb);
        t.cc = color_of(d, m, rc);
    }
    if (t.inv == 0.0f) {
        return false;
    }
    float l0 = ((t.b.x - s.x) * (t.c.y - s.y) - (t.b.y - s.y) * (t.c.x - s.x)) * t.inv;
    float l1 = ((t.c.x - s.x) * (t.a.y - s.y) - (t.c.y - s.y) * (t.a.x - s.x)) * t.inv;
    float l2 = 1.0f - l0 - l1;
    float3 mix = t.ca * l0 + t.cb * l1 + t.cc * l2;
    out = clamp(mix * (1.0f / 255.0f), 0.0f, 1.0f);
    return true;
}

inline float lum3(float3 c) {
    return 0.30f * c.x + 0.59f * c.y + 0.11f * c.z;
}

inline float3 clip_color(float3 c) {
    float l = lum3(c);
    float n = min(c.x, min(c.y, c.z)), x = max(c.x, max(c.y, c.z));
    float3 o = c;
    if (n < 0.0f) {
        float den = l - n;
        if (den != 0.0f) {
            o = l + ((o - l) * l) / den;
        }
    }
    if (x > 1.0f) {
        float den = x - l;
        if (den != 0.0f) {
            o = l + ((o - l) * (1.0f - l)) / den;
        }
    }
    return o;
}

inline float3 set_lum(float3 c, float l) {
    return clip_color(c + (l - lum3(c)));
}

inline float sat3(float3 c) {
    return max(c.x, max(c.y, c.z)) - min(c.x, min(c.y, c.z));
}

inline float3 set_sat(float3 c, float s) {
    float mn = min(c.x, min(c.y, c.z)), mx = max(c.x, max(c.y, c.z));
    if (mx > mn) {
        return (c - mn) * s / (mx - mn);
    }
    return float3(0.0f);
}

inline float separable(uint mode, float b, float s) {
    switch (mode) {
    case 1: return b * s;
    case 2: return b + s - b * s;
    case 3: return b <= 0.5f ? 2.0f * b * s : 1.0f - 2.0f * (1.0f - b) * (1.0f - s);
    case 4: return min(b, s);
    case 5: return max(b, s);
    case 6: return b <= 0.0f ? 0.0f : (s >= 1.0f ? 1.0f : min(b / (1.0f - s), 1.0f));
    case 7: return b >= 1.0f ? 1.0f : (s <= 0.0f ? 0.0f : 1.0f - min((1.0f - b) / s, 1.0f));
    case 8: return s <= 0.5f ? 2.0f * b * s : 1.0f - 2.0f * (1.0f - b) * (1.0f - s);
    case 9: {
        if (s <= 0.5f) {
            return b - (1.0f - 2.0f * s) * b * (1.0f - b);
        }
        float dd = b <= 0.25f ? ((16.0f * b - 12.0f) * b + 4.0f) * b : sqrt(b);
        return b + (2.0f * s - 1.0f) * (dd - b);
    }
    case 10: return fabs(b - s);
    default: return b + s - 2.0f * b * s;
    }
}

inline float3 blend_mode(uint mode, float3 b, float3 s) {
    switch (mode) {
    case 0: return s;
    case 12: return set_lum(set_sat(s, sat3(b)), lum3(b));
    case 13: return set_lum(set_sat(b, sat3(s)), lum3(b));
    case 14: return set_lum(s, lum3(b));
    case 15: return set_lum(b, lum3(s));
    default:
        return clamp(float3(separable(mode, b.x, s.x), separable(mode, b.y, s.y),
                            separable(mode, b.z, s.z)), 0.0f, 1.0f);
    }
}

// Lienzo de una muestra con alfa recta, como el del dibujo en CPU.
inline void composite(thread float4 &rgba, float3 source, float alpha, uint mode) {
    alpha = clamp(alpha, 0.0f, 1.0f);
    if (alpha <= 0.0f) {
        return;
    }
    float3 cs = clamp(source, 0.0f, 1.0f);
    if (rgba.w == 0.0f && mode == 0u) {
        rgba = float4(cs, alpha);
        return;
    }
    float3 cb = rgba.xyz;
    float ab = rgba.w;
    float ar = ab + alpha - ab * alpha;
    if (ar <= 0.0f) {
        rgba = float4(0.0f);
        return;
    }
    float t = alpha / ar;
    float3 cr;
    if (mode == 0u) {
        cr = (1.0f - t) * cb + t * cs;
    } else {
        float3 mixed = blend_mode(mode, cb, cs);
        cr = (1.0f - t) * cb + t * ((1.0f - ab) * cs + ab * mixed);
    }
    rgba = float4(clamp(cr, 0.0f, 1.0f), clamp(ar, 0.0f, 1.0f));
}

inline float mask_luminance(constant ShadeParams &P, thread const Bufs &B, constant ShadeInfo &sh,
                            uint idx, float2 s) {
    if (sh.mask_bbox != 0u) {
        float x = sh.ia * s.x + sh.ic * s.y + sh.ie;
        float y = sh.ib * s.x + sh.id * s.y + sh.iff;
        if (!(x >= sh.bx0 && x <= sh.bx1 && y >= sh.by0 && y <= sh.by1)) {
            return 0.0f;
        }
    }
    if (sh.mask_alpha <= 0.0f) {
        return 0.0f;
    }
    float3 c;
    if (!geom_color(P, B, sh.mask_geom, idx, s, c)) {
        return 0.0f;
    }
    return clamp(lum3(c) * sh.mask_alpha, 0.0f, 1.0f);
}

// El programa de la página en una muestra: lista plana de sombreados.
inline float3 evaluate(constant ShadeParams &P, thread const Bufs &B, uint idx, float2 s) {
    float4 canvas = float4(0.0f);
    float3 acc = float3(0.0f);
    bool opaque = false;
    for (uint i = 0; i < P.count; i++) {
        constant ShadeInfo &sh = P.shades[i];
        if (sh.alpha <= 0.0f) {
            continue;
        }
        float mask = sh.has_mask != 0u ? mask_luminance(P, B, sh, idx, s) : 1.0f;
        float3 color;
        if (!geom_color(P, B, sh.geom, idx, s, color)) {
            continue;
        }
        float alpha = clamp(sh.alpha * mask, 0.0f, 1.0f);
        if (alpha <= 0.0f) {
            continue;
        }
        float3 src = clamp(color, 0.0f, 1.0f);
        if (opaque) {
            float3 mixed = sh.blend == 0u ? src : blend_mode(sh.blend, acc, src);
            acc = (1.0f - alpha) * acc + alpha * mixed;
            continue;
        }
        if (sh.blend == 0u && alpha >= 1.0f) {
            acc = src;
            opaque = true;
            continue;
        }
        composite(canvas, src, alpha, sh.blend);
    }
    if (opaque) {
        return clamp(acc, 0.0f, 1.0f);
    }
    float a = clamp(canvas.w, 0.0f, 1.0f);
    return clamp(clamp(canvas.xyz, 0.0f, 1.0f) * a + (1.0f - a), 0.0f, 1.0f);
}

kernel void shade(device const uchar *d0 [[buffer(0)]], device const uchar *d1 [[buffer(1)]],
                  device const uchar *d2 [[buffer(2)]], device const uchar *d3 [[buffer(3)]],
                  device const uint *v0 [[buffer(4)]], device const uint *v1 [[buffer(5)]],
                  device const uint *v2 [[buffer(6)]], device const uint *v3 [[buffer(7)]],
                  device uchar *out [[buffer(8)]], constant ShadeParams &P [[buffer(9)]],
                  constant float2 *offs [[buffer(10)]], uint pix [[thread_position_in_grid]]) {
    if (pix >= P.width * P.height) {
        return;
    }
    TriCache cache[4];
    for (uint i = 0; i < 4u; i++) {
        cache[i].key = 0u;
    }
    Bufs B = {{d0, d1, d2, d3}, {v0, v1, v2, v3}, cache};
    uint px = pix % P.width, py = pix / P.width;
    float3 sum = float3(0.0f);
    for (uint k = 0; k < P.samples; k++) {
        float2 s = float2(float(px), float(py)) + R2[k];
        sum += clamp(evaluate(P, B, pix * P.samples + k, s), 0.0f, 1.0f) * 255.0f;
    }
    float3 avg = floor(sum / float(P.samples) + 0.5f);
    avg = clamp(avg, 0.0f, 255.0f);
    out[pix * 3u] = uchar(avg.x);
    out[pix * 3u + 1u] = uchar(avg.y);
    out[pix * 3u + 2u] = uchar(avg.z);
}
