// SPDX-License-Identifier: AGPL-3.0-or-later
// GPU blending (#565, ADR 0021): one full-screen pass combines a group's
// picture `src` with what is under it, `dst`, both premultiplied, by the
// W3C compositing formulas. Mirrors `locus_export::gpu_scene::blend`, which
// a test holds to the PNG writer's.

struct Combine { mode: u32, opacity: f32, pad: vec2<f32> };
@group(0) @binding(0) var dst: texture_2d<f32>;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(1) @binding(0) var<uniform> u: Combine;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn lum(c: vec3<f32>) -> f32 { return dot(c, vec3<f32>(0.3, 0.59, 0.11)); }

fn set_lum(c0: vec3<f32>, l0: f32) -> vec3<f32> {
  var c = c0 + (l0 - lum(c0));
  let l = lum(c);
  let n = min(c.r, min(c.g, c.b));
  let x = max(c.r, max(c.g, c.b));
  if (n < 0.0) { c = l + (c - l) * l / (l - n); }
  if (x > 1.0) { c = l + (c - l) * (1.0 - l) / (x - l); }
  return c;
}

fn sat(c: vec3<f32>) -> f32 { return max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b)); }

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
  let n = min(c.r, min(c.g, c.b));
  let x = max(c.r, max(c.g, c.b));
  if (x <= n) { return vec3<f32>(0.0); }
  return (c - n) * s / (x - n);
}

fn hard(b: f32, s: f32) -> f32 {
  if (s <= 0.5) { return b * 2.0 * s; }
  let t = 2.0 * s - 1.0;
  return b + t - b * t;
}

// Mode numbers: `blend_gpu::mode_index`.
fn mix_(b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
  switch (u.mode) {
    case 1u: { return b * s; }
    case 2u: { return b + s - b * s; }
    case 3u: { return vec3<f32>(hard(s.r, b.r), hard(s.g, b.g), hard(s.b, b.b)); }
    case 4u: { return min(b, s); }
    case 5u: { return max(b, s); }
    case 6u: { return abs(b - s); }
    case 7u: { return b + s - 2.0 * b * s; }
    case 8u: { return set_lum(set_sat(s, sat(b)), lum(b)); }
    case 9u: { return set_lum(set_sat(b, sat(s)), lum(b)); }
    case 10u: { return set_lum(s, lum(b)); }
    case 11u: { return set_lum(b, lum(s)); }
    default: { return s; }
  }
}

@fragment fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
  let p = vec2<i32>(at.xy);
  let d = textureLoad(dst, p, 0);
  let s = textureLoad(src, p, 0) * u.opacity;
  if (s.a <= 0.0) { return d; }
  let cs = s.rgb / s.a;
  var cb = vec3<f32>(0.0);
  if (d.a > 0.0) { cb = d.rgb / d.a; }
  let rgb = s.rgb * (1.0 - d.a) + s.a * d.a * mix_(cb, cs) + (1.0 - s.a) * d.rgb;
  return vec4<f32>(rgb, s.a + d.a - s.a * d.a);
}
