// SPDX-License-Identifier: AGPL-3.0-or-later
// GPU blending (#565, ADR 0021): one group's shapes, by stencil then cover.
// `vs_fan`/`fs_fan` wind a shape's triangle fans into the stencil (colour
// untouched); `vs_cover`/`fs_cover` paint its box where the stencil passes
// the shape's rule, clearing the stencil as they go. Mirrors
// `locus_export::gpu_scene::{gradient_t, gradient_colour}`.

// Scene point (mm from the scene's origin) to clip space.
struct View { m: vec4<f32>, t: vec4<f32> };

struct Shape {
  lo: vec2<f32>,
  hi: vec2<f32>,
  // Straight RGBA, for a solid paint.
  colour: vec4<f32>,
  // The gradient, in its frame.
  ga: vec2<f32>,
  gb: vec2<f32>,
  // Scene point to frame point: (m.x s.x + m.y s.y + t.x, m.z s.x + m.w s.y + t.y).
  m: vec4<f32>,
  t: vec2<f32>,
  ratio: f32,
  opacity: f32,
  // 0 solid, 1 linear, 2 radial, 3 elliptical, 4 conic.
  kind: u32,
  // The gradient's row in the ramp texture.
  row: u32,
  pad: vec2<u32>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(1) @binding(0) var<uniform> shape: Shape;
@group(1) @binding(1) var ramp: texture_2d<f32>;

fn clip_pos(s: vec2<f32>) -> vec4<f32> {
  return vec4<f32>(
    view.m.x * s.x + view.m.y * s.y + view.t.x,
    view.m.z * s.x + view.m.w * s.y + view.t.y,
    0.0,
    1.0,
  );
}

@vertex fn vs_fan(@location(0) s: vec2<f32>) -> @builtin(position) vec4<f32> {
  return clip_pos(s);
}

// Nothing is written: the pipeline's colour mask is empty.
@fragment fn fs_fan() -> @location(0) vec4<f32> {
  return vec4<f32>(0.0);
}

struct Covered {
  @builtin(position) pos: vec4<f32>,
  @location(0) s: vec2<f32>,
};

@vertex fn vs_cover(@builtin(vertex_index) i: u32) -> Covered {
  var corners = array<vec2<f32>, 6>(
    vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
    vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
  );
  let s = mix(shape.lo, shape.hi, corners[i]);
  var o: Covered;
  o.pos = clip_pos(s);
  o.s = s;
  return o;
}

// Where scene point `s` lies along the gradient: `gradient_t`.
fn param(s: vec2<f32>) -> f32 {
  let p = vec2<f32>(
    shape.m.x * s.x + shape.m.y * s.y + shape.t.x,
    shape.m.z * s.x + shape.m.w * s.y + shape.t.y,
  );
  let d = shape.gb - shape.ga;
  let q = p - shape.ga;
  let len = length(d);
  switch shape.kind {
    case 1u: {
      let l2 = dot(d, d);
      if (l2 > 0.0) { return dot(q, d) / l2; }
      return 0.0;
    }
    case 2u: {
      if (len > 0.0) { return length(q) / len; }
      return 0.0;
    }
    case 3u: {
      if (len <= 0.0) { return 0.0; }
      let u = d / len;
      let x = dot(q, u) / len;
      let y = (q.x * u.y - q.y * u.x) / (len * shape.ratio);
      return sqrt(x * x + y * y);
    }
    default: {
      let tau = 6.283185307179586;
      let a = atan2(q.y, q.x) - atan2(d.y, d.x);
      return (a - tau * floor(a / tau)) / tau;
    }
  }
}

// The ramp's colour at `t`, linearly between texels: `gradient_colour`.
fn ramp_at(t0: f32) -> vec4<f32> {
  var t = t0;
  // Not a number: the start, as on the processor.
  if (!(t == t)) { t = 0.0; }
  t = clamp(t, 0.0, 1.0);
  let x = t * 255.0;
  let i = min(u32(floor(x)), 254u);
  let k = x - f32(i);
  let row = i32(shape.row);
  let a = textureLoad(ramp, vec2<i32>(i32(i), row), 0);
  let b = textureLoad(ramp, vec2<i32>(i32(i) + 1, row), 0);
  let c = mix(a, b, k);
  return vec4<f32>(c.rgb, c.a * shape.opacity);
}

@fragment fn fs_cover(o: Covered) -> @location(0) vec4<f32> {
  var c = shape.colour;
  if (shape.kind != 0u) {
    c = ramp_at(param(o.s));
  }
  // Premultiplied, as the groups are combined.
  return vec4<f32>(c.rgb * c.a, c.a);
}
