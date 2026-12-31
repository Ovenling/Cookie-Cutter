// The immutable source and CPU reference use straight sRGBA bytes. The
// opaque preview can be copied to the swap chain. Keep the annotation
// layer separate so an eraser cannot reveal the unfiltered screenshot.
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var display: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<storage, read> words: array<vec4f>;
@group(0) @binding(3) var<storage, read_write> horizontal: array<u32>;

fn premultiply(c: vec4u) -> vec4u {
    return vec4u((c.rgb * c.a + 127u) / 255u, c.a);
}

fn over(dst: vec4u, src: vec4u) -> vec4u {
    if src.a == 0u { return dst; }
    if src.a == 255u { return src; }
    let back = dst.a * (255u - src.a);
    let alpha = src.a * 255u + back;
    let rgb = (src.rgb * src.a * 255u + dst.rgb * back + alpha/2u) / alpha;
    return vec4u(rgb, (alpha + 127u) / 255u);
}

fn original(p: vec2i) -> vec4u {
    return vec4u(round(textureLoad(source, p, 0) * 255.0));
}

// Same symmetric weights, premultiplication and rounding as BlurKernel.
fn weight(distance: u32) -> u32 {
    return u32(words[u32(words[1].x) + distance/4u][distance%4u]);
}
fn weighted_average(sum: vec4u) -> vec4u {
    let divisor = u32(words[1].z);
    return (sum + divisor/2u) / divisor;
}

@compute @workgroup_size(8,8)
fn blur_rows(@builtin(global_invocation_id) id: vec3u) {
    let area = vec4u(words[0]);
    let r = i32(words[1].y);
    if id.x >= area.z || id.y >= area.w + u32(2*r) { return; }
    let p = vec2i(area.xy + id.xy) - vec2i(0,r);
    let size = vec2i(textureDimensions(source));
    var sum = vec4u(0);
    if p.y >= 0 && p.y < size.y {
        for (var x = max(0,p.x-r); x <= min(p.x+r,size.x-1); x++) {
            sum += premultiply(original(vec2i(x,p.y))) * weight(u32(abs(x-p.x)));
        }
    }
    let c = weighted_average(sum);
    horizontal[id.y * area.z + id.x] = c.r | (c.g<<8u) | (c.b<<16u) | (c.a<<24u);
}

fn blur_column(pos: vec2u, width: u32, r: u32) -> vec4u {
    var sum = vec4u(0);
    for (var i = 0u; i <= 2u*r; i++) {
        let c = horizontal[(pos.y + i)*width + pos.x];
        sum += ((vec4u(c) >> vec4u(0,8,16,24)) & vec4u(255)) * weight(u32(abs(i32(i)-i32(r))));
    }
    let c = weighted_average(sum);
    if c.a == 0u { return vec4u(0); }
    return vec4u(min(vec3u(255), (c.rgb*255u + c.a/2u)/c.a), c.a);
}

fn inside(p: vec2f, b: vec4f) -> bool {
    return all(p >= b.xy) && all(p < b.zw);
}

fn contains_shape(p: vec2f, b: vec4f, ellipse: bool, corner: vec2f) -> bool {
    let half_size = (b.zw - b.xy) * 0.5;
    if any(half_size <= vec2f(0.0)) { return false; }
    if ellipse {
        let q = (p - (b.xy+b.zw)*0.5)/half_size;
        return dot(q,q) <= 1.0;
    }
    if !inside(p,b) { return false; }
    let radius = min(corner,half_size);
    if any(radius <= vec2f(0.0)) { return true; }
    let q = (p - clamp(p,b.xy+radius,b.zw-radius))/radius;
    return dot(q,q) <= 1.0;
}

fn project(p: vec2f, edge: vec4f) -> f32 {
    let v = edge.zw - edge.xy;
    let len2 = dot(v,v);
    if len2 <= 0.0 { return 0.0; }
    return clamp(dot(p-edge.xy,v)/len2,0.0,1.0);
}

fn crosses(p:vec2f, edge:vec4f) -> bool {
    return ((edge.y>p.y) != (edge.w>p.y)) &&
        p.x < (edge.z-edge.x)*(p.y-edge.y)/(edge.w-edge.y) + edge.x;
}

fn coverage(p:vec2f, start:u32, end:u32, size:f32, hardness:f32) -> f32 {
    var amount = 0.0;
    for (var j = start; j < end; j += 2u) {
        let a = words[j];
        let b = words[j+1u];
        let t = project(p,vec4f(a.xy,b.xy));
        let s = mix(a,b,t);
        let d = distance(p,s.xy);
        let radius = size*s.z;
        if d < radius {
            var k = s.w;
            if d > radius*hardness {
                k *= (radius-d)/(radius*(1.0-hardness));
            }
            amount = max(amount,k);
            if amount >= 1.0 { break; }
        }
    }
    return amount;
}

@compute @workgroup_size(8,8)
fn compose(@builtin(global_invocation_id) id: vec3u) {
    // Header: x,y,w,h | record end, blur radius | blur mask
    let area = vec4u(words[0]);
    if any(id.xy >= area.zw) { return; }
    let pixel = vec2i(area.xy + id.xy);
    let p = vec2f(pixel) + 0.5;
    let r = u32(words[1].y);
    var base = original(pixel);
    if r > 0u && inside(p,words[2]) {
        base = blur_column(id.xy,area.z,r);
    }

    var layer = vec4u(0);
    var i = 3u;
    while i < u32(words[1].x) {
        // Record: type,end,params | inverse x,scale | inverse y,scale |
        // local bounds | stroke color | fill color | optional geometry
        let record = words[i];
        let kind = u32(record.x);
        let ix = words[i+1u];
        let iy = words[i+2u];
        let q = vec2f(dot(p,ix.xy)+ix.z,dot(p,iy.xy)+iy.z);
        let scale = vec2f(ix.w,iy.w);
        let bounds = words[i+3u];
        var c = words[i+4u];
        let fill = words[i+5u];
        var j = i+6u;
        i = u32(record.y);
        if kind <= 2u {
            if !contains_shape(q,bounds,kind == 2u,record.w/scale) { continue; }
            let inset = record.z/scale;
            let inner = bounds + vec4f(inset,-inset);
            if contains_shape(q,inner,kind == 2u,max(0.0,record.w-record.z)/scale) { c = fill; }
        } else if kind <= 4u {
            let k = coverage(q,j,i,record.z,record.w);
            if kind == 4u {
                layer.a = u32(f32(layer.a)*(1.0-k) + 0.5);
                continue;
            }
            c.a *= k;
        } else if kind == 5u {
            var stroke = false;
            var within = false;
            for (; j < i; j++) {
                let e = words[j];
                if distance(p,mix(e.xy,e.zw,project(p,e))) <= record.z*0.5 {
                    stroke = true;
                    break;
                }
                if crosses(p,e) { within = !within; }
            }
            if !stroke && !within { continue; }
            if !stroke { c = fill; }
        } else {
            let axis = words[j];
            j++;
            var hit = false;
            while j < i {
                let end = j+1u+u32(words[j].x);
                j++;
                for (; j < end; j++) {
                    if crosses(p,words[j]) { hit = !hit; }
                }
                if hit { break; }
            }
            if !hit { continue; }
            c = mix(c,fill,project(p,axis));
        }
        layer = over(layer,vec4u(c*255.0+0.5));
    }
    let result = over(vec4u(24,24,28,255),over(base,layer));
    textureStore(display,pixel,vec4f(result)/255.0);
}
