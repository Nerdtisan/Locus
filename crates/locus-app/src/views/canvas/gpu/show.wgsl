// SPDX-License-Identifier: AGPL-3.0-or-later
// GPU blending (#565, ADR 0021): the combined picture, premultiplied, drawn
// into the canvas's rectangle of egui's own pass.

@group(0) @binding(0) var picture: texture_2d<f32>;

struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  var o: Out;
  o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
  o.uv = vec2<f32>(p.x, 1.0 - p.y);
  return o;
}

@fragment fn fs(o: Out) -> @location(0) vec4<f32> {
  let size = vec2<f32>(textureDimensions(picture));
  let at = clamp(o.uv * size, vec2<f32>(0.0), size - 1.0);
  return textureLoad(picture, vec2<i32>(at), 0);
}
