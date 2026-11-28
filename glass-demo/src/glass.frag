#version 330 core
// Liquid Glass prototype. Everything is drawn in one pass:
//   bg()     = the "content layer" (in the real app: a texture of the rendered UI)
//   scene()  = signed distance to the union of all glass shapes (smooth-min = merging)
// Glass pixels sample bg() at a refracted position (edge lensing), blurred,
// with per-channel offsets (chromatic dispersion), saturation boost,
// luminance-mapped tint, a specular rim lit from u_light_ang and a touch glow.
out vec4 frag;

uniform vec2 u_res;      // viewport size in px
uniform vec2 u_org;      // viewport origin in window px (bottom-left)
uniform float u_time;
uniform int u_n;
uniform vec4 u_box[8];   // centre.xy, half-size.xy (px, top-left origin)
uniform float u_rad[8];  // corner radius px
uniform vec2 u_mouse;    // px, top-left origin
uniform float u_merge;   // smooth-min radius px
uniform float u_refr;    // refraction displacement px
uniform float u_blur;    // blur radius px
uniform float u_bezel;   // width of the curved rim px
uniform float u_chroma;  // dispersion px
uniform float u_tint;    // 0..1
uniform float u_sat;     // saturation multiplier
uniform float u_light_ang;
uniform vec3 u_tint_col;
uniform float u_scale;   // pixels per point

float sd_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float smin(float a, float b, float k) {
    float h = clamp(0.5 + 0.5 * (b - a) / k, 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

float scene(vec2 p) {
    float d = 1e5;
    for (int i = 0; i < 8; i++) {
        if (i >= u_n) break;
        vec4 b = u_box[i];
        float di = sd_box(p - b.xy, b.zw, u_rad[i]);
        d = (i == 0) ? di : smin(d, di, u_merge);
    }
    return d;
}

float hash(float x) { return fract(sin(x * 12.9898) * 43758.5453); }

vec3 bg(vec2 p) {
    vec2 uv = p / u_res.y;
    float t = u_time * 0.12;
    vec3 col = vec3(0.045, 0.03, 0.08);
    vec2 c1 = vec2(0.45 + 0.25 * sin(t * 1.3), 0.35 + 0.20 * cos(t * 1.1));
    vec2 c2 = vec2(1.15 + 0.30 * cos(t * 0.9), 0.75 + 0.18 * sin(t * 1.7));
    vec2 c3 = vec2(0.95 + 0.40 * sin(t * 0.7 + 1.0), 0.18 + 0.12 * cos(t * 1.3));
    col += u_tint_col * 1.05 * exp(-dot(uv - c1, uv - c1) * 5.0);
    col += vec3(0.16, 0.25, 0.85) * exp(-dot(uv - c2, uv - c2) * 4.0);
    col += vec3(1.0, 0.55, 0.30) * 0.75 * exp(-dot(uv - c3, uv - c3) * 7.0);

    // album cover with concentric grooves (shows the lensing clearly)
    vec2 q = uv - vec2(0.36, 0.52);
    if (abs(q.x) < 0.24 && abs(q.y) < 0.24) {
        float r = length(q);
        vec3 a = mix(vec3(1.0, 0.48, 0.78), vec3(0.22, 0.12, 0.66), smoothstep(0.0, 0.32, r));
        a = mix(a, u_tint_col, 0.25);
        a *= 0.78 + 0.22 * sin(r * 95.0);
        col = a;
    }

    // text-like lines on the right
    vec2 g = uv - vec2(0.80, 0.30);
    if (g.x > 0.0 && g.x < 0.75 && g.y > 0.0 && g.y < 0.52) {
        float row = floor(g.y * 20.0);
        float fy = fract(g.y * 20.0);
        float len = 0.22 + 0.45 * hash(row + 3.0);
        if (fy > 0.36 && fy < 0.64 && g.x < len) col = mix(col, vec3(0.96), 0.88);
    }

    // faint grid
    vec2 gr = abs(fract(uv * 14.0) - 0.5);
    col += 0.03 * smoothstep(0.47, 0.5, max(gr.x, gr.y));
    return col;
}

void main() {
    vec2 fc = gl_FragCoord.xy - u_org;
    vec2 p = vec2(fc.x, u_res.y - fc.y);
    float d = scene(p);
    vec3 base = bg(p);

    // soft, offset drop shadow (deeper under bigger shapes would come from per-shape size)
    float ds = scene(p - vec2(0.0, 12.0 * u_scale));
    float sh = exp(-max(ds, 0.0) / (22.0 * u_scale)) * 0.42;
    vec3 outside = base * (1.0 - sh * step(0.0, d));
    if (d > 2.0) { frag = vec4(outside, 1.0); return; }

    // outward surface normal from the SDF gradient
    float e = 1.0;
    vec2 n = vec2(scene(p + vec2(e, 0.0)) - scene(p - vec2(e, 0.0)),
                  scene(p + vec2(0.0, e)) - scene(p - vec2(0.0, e)));
    n = normalize(n + 1e-6);
    float depth = max(-d, 0.0);
    float t = clamp(depth / (u_bezel * u_scale), 0.0, 1.0);
    // convex rim: steep at the edge, flat in the middle
    float bend = 1.0 - sqrt(1.0 - (1.0 - t) * (1.0 - t));

    // lensing: the rim pulls in content from just outside the shape
    vec2 sp = p + n * bend * u_refr * u_scale;
    vec2 cofs = n * bend * u_chroma * u_scale;

    vec3 acc = vec3(0.0);
    const int TAPS = 12;
    for (int i = 0; i < TAPS; i++) {
        float a = float(i) * 2.39996;
        float r = u_blur * u_scale * sqrt((float(i) + 0.5) / float(TAPS));
        vec2 o = vec2(cos(a), sin(a)) * r;
        acc.r += bg(sp + o + cofs).r;
        acc.g += bg(sp + o).g;
        acc.b += bg(sp + o - cofs).b;
    }
    vec3 gcol = acc / float(TAPS);

    // saturation boost keeps the colour of what is behind (plain blur goes grey)
    float l = dot(gcol, vec3(0.2126, 0.7152, 0.0722));
    gcol = mix(vec3(l), gcol, u_sat);
    // coloured glass: tint mapped to the brightness of the content behind
    vec3 tone = mix(u_tint_col * 0.45, vec3(1.0), clamp(l * 1.4, 0.0, 1.0));
    gcol = mix(gcol, gcol * tone, u_tint);
    // slight dimming for legibility of white text on top
    gcol = mix(gcol, vec3(0.07, 0.07, 0.10), 0.16);

    // specular rim from a light at u_light_ang, weaker bounce on the far side
    vec2 L = vec2(cos(u_light_ang), -sin(u_light_ang));
    float rim = exp(-depth / (1.8 * u_scale));
    float spec = pow(max(dot(n, L), 0.0), 2.5) * rim * 0.95
               + pow(max(dot(n, -L), 0.0), 3.0) * rim * 0.35;
    float fres = pow(1.0 - t, 5.0) * 0.10;

    // touch illumination: glows from under the pointer when it is inside the glass
    float md = length(p - u_mouse);
    float inside_m = step(scene(u_mouse), 0.0);
    float glow = exp(-md * md / (2.0 * pow(110.0 * u_scale, 2.0))) * 0.12 * inside_m;

    vec3 col = gcol + vec3(spec + fres + glow);
    float aa = smoothstep(1.2, -1.2, d);
    frag = vec4(mix(outside, col, aa), 1.0);
}
