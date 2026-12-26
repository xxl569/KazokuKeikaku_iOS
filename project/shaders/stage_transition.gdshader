shader_type canvas_item;

// 《家族计画 ～追忆～》主舞台 GLES3/Metal 兼容统一渲染着色器
// 支持：直通显示、大画布 UV 卷屏（禁 CPU 裁切）、CrossFade、水平/垂直擦除/滑动/推入、
// 百叶窗、四方向矩形扩散、纯色淡入淡出、以及 320x240 线性 R8 灰度遮罩擦除。

uniform sampler2D tex_from : filter_linear, repeat_disable;
uniform sampler2D tex_to : filter_linear, repeat_disable;
uniform sampler2D tex_mask : filter_linear, repeat_disable;

// 0=直通(tex_to), 1=CrossFade, 2=MaskWipe, 3=HorizWipeL2R, 4=HorizWipeR2L,
// 5=VertWipeT2B, 6=VertWipeB2T, 7=HorizPushL2R, 8=HorizPushR2L,
// 9=VertPushT2B, 10=VertPushB2T, 11=HorizBlinds, 12=VertBlinds,
// 13=IrisOut, 14=FadeColor
uniform int trans_mode = 0;
uniform float progress : hint_range(0.0, 1.0) = 1.0;
uniform bool mask_invert = false;
uniform vec3 fade_color = vec3(0.0, 0.0, 0.0);

// 大画布卷屏 UV 参数（默认 640x480 时 offset=(0,0), scale=(1,1)）
uniform vec2 scroll_uv_offset = vec2(0.0, 0.0);
uniform vec2 scroll_uv_scale = vec2(1.0, 1.0);

void fragment() {
    vec2 uv = UV;
    vec2 scrolled_uv = clamp(uv * scroll_uv_scale + scroll_uv_offset, vec2(0.0), vec2(1.0));
    vec4 col_from = texture(tex_from, uv);
    vec4 col_to = texture(tex_to, scrolled_uv);
    float p = clamp(progress, 0.0, 1.0);
    vec4 out_col = col_to;

    if (trans_mode == 0) {
        out_col = col_to;
    } else if (trans_mode == 1) {
        out_col = mix(col_from, col_to, p);
    } else if (trans_mode == 2) {
        float m = texture(tex_mask, uv).r;
        if (mask_invert) {
            m = 1.0 - m;
        }
        float edge = 0.08;
        float t = smoothstep(m - edge, m + edge, p * (1.0 + edge * 2.0) - edge);
        out_col = mix(col_from, col_to, clamp(t, 0.0, 1.0));
    } else if (trans_mode == 3) {
        out_col = (uv.x <= p) ? col_to : col_from;
    } else if (trans_mode == 4) {
        out_col = ((1.0 - uv.x) <= p) ? col_to : col_from;
    } else if (trans_mode == 5) {
        out_col = (uv.y <= p) ? col_to : col_from;
    } else if (trans_mode == 6) {
        out_col = ((1.0 - uv.y) <= p) ? col_to : col_from;
    } else if (trans_mode == 7) {
        if (uv.x < p) {
            out_col = texture(tex_to, vec2(uv.x + (1.0 - p), uv.y));
        } else {
            out_col = texture(tex_from, vec2(uv.x - p, uv.y));
        }
    } else if (trans_mode == 8) {
        float cut = 1.0 - p;
        if (uv.x >= cut) {
            out_col = texture(tex_to, vec2(uv.x - cut, uv.y));
        } else {
            out_col = texture(tex_from, vec2(uv.x + p, uv.y));
        }
    } else if (trans_mode == 9) {
        if (uv.y < p) {
            out_col = texture(tex_to, vec2(uv.x, uv.y + (1.0 - p)));
        } else {
            out_col = texture(tex_from, vec2(uv.x, uv.y - p));
        }
    } else if (trans_mode == 10) {
        float cut = 1.0 - p;
        if (uv.y >= cut) {
            out_col = texture(tex_to, vec2(uv.x, uv.y - cut));
        } else {
            out_col = texture(tex_from, vec2(uv.x, uv.y + p));
        }
    } else if (trans_mode == 11) {
        float stripe = fract(uv.y * 16.0);
        out_col = (stripe <= p) ? col_to : col_from;
    } else if (trans_mode == 12) {
        float stripe = fract(uv.x * 20.0);
        out_col = (stripe <= p) ? col_to : col_from;
    } else if (trans_mode == 13) {
        vec2 d = abs(uv - vec2(0.5)) * 2.0;
        float dist = max(d.x, d.y);
        out_col = (dist <= p) ? col_to : col_from;
    } else if (trans_mode == 14) {
        out_col = mix(col_from, vec4(fade_color, 1.0), p);
    }

    COLOR = vec4(out_col.rgb, 1.0);
}
