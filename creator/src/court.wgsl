struct Scene {
    ball: vec4<f32>,
    zone: vec4<f32>,
    rect: vec4<u32>, // dispatch origin and full frame dimensions
}
@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var<storage, read_write> packed: array<u32>;

fn color(p: vec2<f32>) -> vec3<f32> {
    var c = mix(vec3(.055, .09, .15), vec3(.12, .21, .28), p.y / f32(scene.rect.w));
    let grid = vec2<u32>(p) % vec2<u32>(80u);
    if min(grid.x, grid.y) < 2u { c += vec3(.048); }
    let edge = min(p - scene.zone.xy, scene.zone.zw - p);
    if min(edge.x, edge.y) >= 0. {
        c = select(vec3(.10, .31, .32), vec3(.23, .87, .68), min(edge.x, edge.y) < 4.);
    }
    let xy = (p - scene.ball.xy) / scene.ball.z;
    let r2 = dot(xy, xy);
    if r2 < 1. {
        let normal = vec3(xy, sqrt(1. - r2));
        let light = max(0., dot(normal, vec3(-.45, -.6, .66)));
        c = vec3(1., .53, .14) * (.42 + .58 * light) + vec3(.28 * pow(light, 22.));
    }
    return c;
}

fn quant(v: f32) -> u32 { return u32(round(clamp(v, 0., 1023.))); }

@compute @workgroup_size(8, 8)
fn render(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = scene.rect.x + id.x * 8u;
    let y = scene.rect.y + id.y;
    if x >= scene.rect.z || y >= scene.rect.w { return; }
    let base = (y * scene.rect.z + x) / 8u * 5u;
    var words: array<u32, 5>;
    let coeff = vec3(.2126, .7152, .0722);
    for (var i = 0u; i < 4u; i++) {
        let p = vec2<f32>(vec2<u32>(x + 2u*i, y)) + .5;
        let a = color(p);
        let b = color(p + vec2(1., 0.));
        let ya = dot(a, coeff);
        let yb = dot(b, coeff);
        let cb = quant(512. + 224. * (a.b + b.b - ya - yb) / (1. - coeff.b));
        let cr = quant(512. + 224. * (a.r + b.r - ya - yb) / (1. - coeff.r));
        let y1 = quant(64. + 876. * yb);
        let low = cb | (quant(64. + 876. * ya) << 10u) | (cr << 20u) | (y1 << 30u);
        let shift = i * 8u;
        words[i] |= low << shift;
        words[i+1u] = (y1 >> 2u) << shift;
        if shift != 0u { words[i+1u] |= low >> (32u - shift); }
    }
    for (var i = 0u; i < 5u; i++) { packed[base+i] = words[i]; }
}
