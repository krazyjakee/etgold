#![no_main]

use etgold_cvar::{parse_cfg, parse_color_spans, strip_colors, tokenize_commands, InfoString};
use etgold_shader::{derive_pbr_hint, normalize_shader_name, parse_shader_script};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);

    // 1. Fuzz etgold-shader script parser, shader name normalization, and PBR hint derivation.
    let shaders = parse_shader_script(&text);
    for shader in shaders.iter().take(64) {
        let _ = normalize_shader_name(&shader.name);
        let _ = derive_pbr_hint(shader);
    }

    // 2. Fuzz etgold-cvar InfoString validation and wire parser.
    let _ = InfoString::validate(&text);
    let info = InfoString::parse(&text);
    let _ = info.get("mapname");
    let _ = info.get("sv_hostname");

    // 3. Fuzz etgold-cvar command tokenizer and .cfg parser.
    let _ = tokenize_commands(&text);
    let _ = parse_cfg(&text);

    // 4. Fuzz etgold-cvar W:ET color span parser and verify consistency with strip_colors.
    let spans = parse_color_spans(&text);
    let stripped = strip_colors(&text);
    let mut joined = String::with_capacity(stripped.len());
    for span in &spans {
        assert!(
            !span.text.is_empty(),
            "parse_color_spans must never emit empty spans"
        );
        joined.push_str(&span.text);
    }
    assert_eq!(
        joined, stripped,
        "concatenated parse_color_spans text must equal strip_colors output"
    );
});
