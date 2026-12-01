// One layer's triangles, premultiplied, in world units.
struct V { scale: vec2<f32>, offset: vec2<f32> };
@group(0) @binding(0) var<uniform> v: V;
struct O { @builtin(position) pos: vec4<f32>, @location(0) c: vec4<f32> };
@vertex fn vs(@location(0) p: vec2<f32>, @location(1) c: vec4<f32>) -> O {
  var o: O;
  o.pos = vec4<f32>(p * v.scale + v.offset, 0.0, 1.0);
  o.c = c;
  return o;
}
@fragment fn fs(o: O) -> @location(0) vec4<f32> { return o.c; }
