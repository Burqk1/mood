#version 330 core
// Content layer + Liquid Glass in one pass.
// content(p, lod): the album cover blurred to fill the window (ambient, like
//   Apple Music) plus the sharp cover in u_art; `lod` blurs the sharp cover
//   too, which is how glass gets its frost cheaply (mipmaps instead of taps).
// Glass shapes refract content() at their rim (convex bezel), split RGB a
// little, keep saturation, tint toward the accent by brightness, add a
// specular rim, a soft adaptive shadow and a pointer glow.
out vec4 frag;

uniform vec2 u_res;
uniform vec2 u_org;
uniform float u_scale;
uniform sampler2D u_cover;
uniform int u_has_cover;
uniform vec4 u_art;        // x, y, w, h (px, top-left origin)
uniform float u_art_r;     // corner radius px
uniform vec3 u_accent;
uniform vec3 u_base;       // fallback/background colour
uniform int u_n;
uniform vec4 u_box[8];
uniform float u_rad[8];
uniform vec2 u_mouse;
uniform float u_time;
uniform int u_mode;
uniform int u_fixed;
uniform float u_art_alpha;   // fades the sharp cover (mini-player switch)
uniform float u_glass_alpha; // fades the glass shapes       // 1 = pinned theme colour drives the background        // 0 = whole scene, 1 = only the glass boxes (+ shadow) for popups

const float REFR = 22.0;   // rim displacement (points)
const float BEZEL = 20.0;  // rim width (points)
const float CHROMA = 2.2;  // dispersion (points)
const float FROST = 3.6;   // mip level used under glass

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
        d = (i == 0) ? di : smin(d, di, 6.0 * u_scale);
    }
    return d;
}

vec3 sat(vec3 c, float s) {
    float l = dot(c, vec3(0.2126, 0.7152, 0.0722));
    return mix(vec3(l), c, s);
}

vec3 ambient(vec2 p) {
    if (u_fixed == 1) {
        // slow drifting glow of the chosen colour, same darkness as the cover ambient
        vec2 uv = p / u_res;
        vec2 c1 = vec2(0.25 + 0.05 * sin(u_time * 0.07), 0.2);
        vec2 c2 = vec2(0.8, 0.85 + 0.05 * cos(u_time * 0.05));
        float g = 0.75 * exp(-3.0 * dot(uv - c1, uv - c1)) + 0.45 * exp(-4.0 * dot(uv - c2, uv - c2));
        vec3 c = u_accent * (0.10 + 0.22 * g);
        float lum = dot(c, vec3(0.2126, 0.7152, 0.0722));
        c *= min(1.0, 0.115 / max(lum, 1e-3));
        vec2 v = uv - 0.5;
        c *= 1.0 - 0.75 * dot(v, v);
        return c + vec3(0.018, 0.018, 0.02);
    }
    if (u_has_cover == 0) {
        vec2 uv = p / u_res;
        return mix(u_base * 0.9, u_base * 0.35, uv.y);
    }
    // cover zoomed to cover the window, slowly breathing, heavily blurred
    float s = max(u_res.x, u_res.y) * (1.25 + 0.04 * sin(u_time * 0.15));
    vec2 drift = vec2(sin(u_time * 0.07), cos(u_time * 0.05)) * 0.03;
    vec2 cuv = (p - u_res * 0.5) / s + 0.5 + drift;
    vec3 c = textureLod(u_cover, cuv, 7.5).rgb;
    c = sat(c, 1.05) * 0.40;
    // clamp: the cover tints the room, it never lights it
    float lum = dot(c, vec3(0.2126, 0.7152, 0.0722));
    c *= min(1.0, 0.115 / max(lum, 1e-3));
    vec2 v = p / u_res - 0.5;
    c *= 1.0 - 0.75 * dot(v, v);          // vignette
    return c + vec3(0.018, 0.018, 0.02);
}

vec3 content(vec2 p, float lod) {
    vec3 c = ambient(p);
    if (u_has_cover == 1) {
        vec2 h = u_art.zw * 0.5;
        vec2 ctr = u_art.xy + h;
        float d = sd_box(p - ctr, h, u_art_r);
        // soft shadow under the artwork
        float sh = exp(-max(d - 10.0 * u_scale, 0.0) / (34.0 * u_scale));
        float bloom = exp(-max(d, 0.0) / (90.0 * u_scale));
        c *= 1.0 - 0.45 * sh * step(0.0, d);
        c += u_accent * 0.10 * bloom * step(0.0, d);   // album-tinted glow
        if (d < 1.0) {
            vec2 uv = (p - u_art.xy) / u_art.zw;
            vec3 a = textureLod(u_cover, uv, lod).rgb;
            c = mix(c, a, smoothstep(1.0, -1.0, d) * u_art_alpha);
        }
    }
    return c;
}

void main() {
    vec2 fc = gl_FragCoord.xy - u_org;
    vec2 p = vec2(fc.x, u_res.y - fc.y);
    float d = scene(p);
    if (u_mode == 1 && d > 2.0) {
        // popup layer: leave the page alone, only cast a soft shadow
        float dsh = scene(p - vec2(0.0, 12.0 * u_scale));
        float a = 0.5 * exp(-max(dsh, 0.0) / (26.0 * u_scale));
        if (a < 0.01) discard;
        frag = vec4(0.0, 0.0, 0.0, a);
        return;
    }

    vec3 outside = content(p, 0.0);
    // fine grain against banding in the dark gradients
    float grain = fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453) - 0.5;
    outside += grain * 0.012;
    // glass casts a soft shadow onto the content
    float ds = scene(p - vec2(0.0, 10.0 * u_scale));
    outside *= 1.0 - 0.38 * exp(-max(ds, 0.0) / (24.0 * u_scale)) * step(0.0, d);
    if (d > 2.0) { frag = vec4(outside, 1.0); return; }

    vec2 n = vec2(scene(p + vec2(1.0, 0.0)) - scene(p - vec2(1.0, 0.0)),
                  scene(p + vec2(0.0, 1.0)) - scene(p - vec2(0.0, 1.0)));
    n = normalize(n + 1e-6);
    float depth = max(-d, 0.0);
    float t = clamp(depth / (BEZEL * u_scale), 0.0, 1.0);
    float bend = 1.0 - sqrt(1.0 - (1.0 - t) * (1.0 - t));

    vec2 sp = p + n * bend * REFR * u_scale;
    vec2 co = n * bend * CHROMA * u_scale;
    vec3 g = vec3(content(sp + co, FROST).r, content(sp, FROST).g, content(sp - co, FROST).b);

    float l = dot(g, vec3(0.2126, 0.7152, 0.0722));
    g = sat(g, 1.3);
    vec3 tone = mix(u_accent * 0.5, vec3(1.0), clamp(l * 1.5, 0.0, 1.0));
    g = mix(g, g * tone, 0.3);
    // adaptive legibility: darken more when what is behind is bright
    g = mix(g, vec3(0.06, 0.06, 0.08), 0.16 + 0.32 * smoothstep(0.25, 0.75, l));
    if (u_mode == 1) g = mix(g, vec3(0.05, 0.05, 0.06), 0.30);   // menus carry dense text

    vec2 L = vec2(cos(2.2), -sin(2.2));
    float rim = exp(-depth / (1.7 * u_scale));
    float spec = pow(max(dot(n, L), 0.0), 2.5) * rim * 0.85
               + pow(max(dot(n, -L), 0.0), 3.0) * rim * 0.30;
    float fres = pow(1.0 - t, 5.0) * 0.09;
    float md = length(p - u_mouse);
    float glow = exp(-md * md / (2.0 * pow(120.0 * u_scale, 2.0))) * 0.10 * step(scene(u_mouse), 0.0);

    vec3 col = g + vec3(spec + fres + glow);
    frag = vec4(mix(outside, col, smoothstep(1.2, -1.2, d) * u_glass_alpha), 1.0);
}
