use ffx_dxbc::{Container, wgsl};
use wgsl::TextureKind;

fn opcode(code: u32, length: u32, controls: u32) -> u32 {
    (length << 24) | controls | code
}

fn indexed_operand(
    register_type: u32,
    register: u32,
    components: u32,
    selection_mode: u32,
    selection: u32,
) -> [u32; 2] {
    let token =
        components | (selection_mode << 2) | (selection << 4) | (register_type << 12) | (1 << 20);
    [token, register]
}

fn immediate(values: &[u32]) -> Vec<u32> {
    let (components, mode, selection) = if values.len() == 1 {
        (1, 0, 0)
    } else {
        (2, 1, 0xe4) // xyzw
    };
    let mut words = vec![components | (mode << 2) | (selection << 4) | (4 << 12)];
    words.extend_from_slice(values);
    words
}

fn multisampled_chunks() -> (Vec<u8>, Vec<u8>) {
    let mut tokens = vec![0x50, 29]; // ps_5_0, total token count

    // dcl_resource_texture2dms (float, float, float, float) t0, 4
    tokens.push(opcode(88, 4, (4 << 11) | (4 << 16)));
    tokens.extend(indexed_operand(7, 0, 0, 0, 0));
    tokens.push(0x5555);

    // dcl_temps 1
    tokens.push(opcode(104, 2, 0));
    tokens.push(1);

    // dcl_output o0
    tokens.push(opcode(101, 3, 0));
    tokens.extend(indexed_operand(2, 0, 2, 0, 0xf));

    // ld_ms r0, l(0, 0, 0, 0), t0, l(3); mov o0, r0; ret
    tokens.push(opcode(46, 12, 0));
    tokens.extend(indexed_operand(0, 0, 2, 0, 0xf));
    tokens.extend(immediate(&[0, 0, 0, 0]));
    tokens.extend(indexed_operand(7, 0, 2, 1, 0xe4));
    tokens.extend(immediate(&[3]));
    tokens.push(opcode(54, 5, 0));
    tokens.extend(indexed_operand(2, 0, 2, 0, 0xf));
    tokens.extend(indexed_operand(0, 0, 2, 1, 0xe4));
    tokens.push(opcode(62, 1, 0));

    let mut chunk = Vec::with_capacity(tokens.len() * 4);
    for token in tokens {
        chunk.extend_from_slice(&token.to_le_bytes());
    }

    let mut signature = Vec::with_capacity(42);
    signature.extend_from_slice(&1u32.to_le_bytes()); // one output signature element
    signature.extend_from_slice(&0u32.to_le_bytes()); // signature header padding
    signature.extend_from_slice(&32u32.to_le_bytes()); // semantic name offset
    signature.extend_from_slice(&0u32.to_le_bytes()); // semantic index
    signature.extend_from_slice(&64u32.to_le_bytes()); // SV_Target
    signature.extend_from_slice(&3u32.to_le_bytes()); // float components
    signature.extend_from_slice(&0u32.to_le_bytes()); // output register
    signature.push(0xf); // xyzw mask
    signature.push(0xf); // xyzw used mask
    signature.extend_from_slice(&[0; 2]); // signature element padding
    signature.extend_from_slice(b"SV_Target\0");

    (chunk, signature)
}

#[test]
fn multisampled_depth_slot_uses_native_depth_texture_and_expands_load() {
    let (code, output_signature) = multisampled_chunks();
    let container = Container {
        bytes: &[],
        chunks: vec![(*b"SHEX", &code), (*b"OSGN", &output_signature)],
    };

    let color = wgsl::translate_with_multisampled_depth(&container, &[], 2, 0)
        .expect("color multisampled translation");
    assert_eq!(color.textures[0].kind, TextureKind::Multisampled);
    assert!(color.wgsl.contains("var t0: texture_multisampled_2d<f32>"));
    let color_load = color
        .wgsl
        .lines()
        .find(|line| line.contains("textureLoad(t0"))
        .expect("color load emitted");
    assert!(color_load.contains("0x3u, 0x3u, 0x3u, 0x3u"));
    assert!(!color_load.contains("vec4<f32>(textureLoad(t0,"));
    validate_wgsl(&color.wgsl);

    let depth = wgsl::translate_with_multisampled_depth(&container, &[], 2, 1)
        .expect("depth multisampled translation");
    assert_eq!(depth.textures[0].kind, TextureKind::MultisampledDepth);
    assert!(depth.wgsl.contains("var t0: texture_depth_multisampled_2d"));
    let depth_load = depth
        .wgsl
        .lines()
        .find(|line| line.contains("textureLoad(t0"))
        .expect("depth load emitted");
    assert!(depth_load.contains("0x3u, 0x3u, 0x3u, 0x3u"));
    assert!(depth_load.contains("vec4<f32>(textureLoad(t0,"));
    assert!(depth_load.contains(", 0.0, 0.0, 1.0)"));
    validate_wgsl(&depth.wgsl);
}

fn validate_wgsl(source: &str) {
    let module = naga::front::wgsl::parse_str(source).expect("generated WGSL parses");
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .expect("generated WGSL validates");
}
