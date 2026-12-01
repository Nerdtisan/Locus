@group(0) @binding(0) var t: texture_2d<f32>;
struct O { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> O {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  var o: O;
  o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
  o.uv = vec2<f32>(p.x, 1.0 - p.y);
  return o;
}
@fragment fn fs(o: O) -> @location(0) vec4<f32> {
  let s = vec2<f32>(textureDimensions(t));
  return textureLoad(t, vec2<i32>(clamp(o.uv * s, vec2<f32>(0.0), s - 1.0)), 0);
}
