//! The console's quad sample mask (`ID3D12GraphicsCommandList6::OMSetSampleMaskX`
//! in the console SDK reference; `d3d12_xs.h`): pixel programs translated with
//! the mask's preamble ([`super::translate_quad_masked`]), and the plain
//! translation left as it was.

use super::container::{self, SigElement};
use super::{Container, HostShader, emit};
use crate::dxbc::FourCC;
use crate::native::{HwStage, NativeProgram, StageIo};
use crate::{io, ir, resource, structure};

/// A pixel program that writes 1.0 to target 0 and reads nothing.
const WORDS: [u32; 4] = [
    0x7E00_02F2, // v_mov_b32 v0, 1.0
    0xF800_180F,
    0x0000_0000, // exp mrt0, v0, v0, v0, v0 done vm
    0xBF81_0000,
];

fn element(name: &str, kind: u8, interp: u8) -> SigElement {
    SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 9,
        interp,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 15,
        half: false,
    }
}

/// The program's container: its target, and (`position`) an input signature
/// that declares the position the code never reads.
fn container(position: bool) -> Vec<u8> {
    let osg1 = container::signature(&[element("SV_Target", 16, 0)], false);
    let isg1 = container::signature(&[SigElement { usage: 0, ..element("SV_Position", 3, 4) }], false);
    if position {
        crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)])
    } else {
        crate::dxbc::build(&[(FourCC::OSG1, &osg1)])
    }
}

fn native(db_shader_control: u32) -> NativeProgram {
    NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 1,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control,
            patches: vec![],
        },
        code: WORDS.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// The program emitted as a translation does it.
fn emitted(position: bool, db_shader_control: u32) -> HostShader {
    let bytes = container(position);
    let c = Container::parse(&bytes).unwrap();
    let native = native(db_shader_control);
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    emit(&c, &native, &p, &st, &io, &res).unwrap()
}

/// `f` with the console's early depth test given (`super::early_depth` on).
fn with_early_depth<R>(f: impl FnOnce() -> R) -> R {
    super::EARLY_DEPTH_FOR_TESTS.with(|c| c.set(Some(true)));
    let out = f();
    super::EARLY_DEPTH_FOR_TESTS.with(|c| c.set(None));
    out
}

/// FNV-1a over the bytes (the crate has no other hash).
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// The plain translation of the sample programs is what it was before the
/// quad mask was added (2026-11-28, measured on the code without it). A
/// deliberate change to the emitter changes these numbers too: then they are
/// measured again, with this test's subject (the plain translation does not
/// depend on the quad mask) still to be checked by
/// `plain_translations_do_not_change_after_a_masked_one`.
#[test]
fn plain_translations_are_as_before_the_quad_mask() {
    let hashes = [
        fnv(&emitted(false, 0).dxil),
        fnv(&emitted(true, 0).dxil),
        with_early_depth(|| fnv(&emitted(false, 0x1450).dxil)),
    ];
    eprintln!("plain translation hashes: {hashes:#018x?}");
    assert_eq!(hashes, [0x0dfa_e02b_1d51_8ed1, 0xe25d_8d7d_0812_0b2c, 0x02c9_ea54_2674_23d7]);
}

/// The input signature of a translation.
fn inputs(out: &HostShader) -> Vec<SigElement> {
    let c = Container::parse(&out.dxil).unwrap();
    c.part(FourCC::ISG1).map(|p| super::signature(p.data).unwrap()).unwrap_or_default()
}

/// The user-data dword of the quad mask, if the translation reads one.
fn mask_dword(out: &HostShader) -> Option<u32> {
    let kind = crate::native::RootType::Other(super::USER_QUAD_MASK);
    out.user_data.iter().find(|u| u.root == kind).map(|u| u.index)
}

fn validate(dxil: &[u8]) {
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        v.validate(&mut dxil.to_vec()).expect("the translation validates");
    }
}

/// With the quad mask the program reads the mask's dword and a position
/// (its own, or one added), discards, and still validates; without it the
/// same program comes out as it was, before and after a masked one.
#[test]
fn a_masked_translation_reads_the_mask_and_the_position() {
    for position in [false, true] {
        let plain = emitted(position, 0);
        let masked = super::lower::with_quad_mask(|| emitted(position, 0));
        assert_ne!(plain.dxil, masked.dxil);
        assert_eq!(mask_dword(&plain), None);
        assert!(mask_dword(&masked).is_some(), "the mask's dword is read");
        let positions: Vec<_> = inputs(&masked).into_iter().filter(|e| e.kind == 3).collect();
        assert_eq!(positions.len(), 1, "one position input (position declared: {position})");
        assert_eq!(inputs(&plain).iter().filter(|e| e.kind == 3).count(), usize::from(position));
        assert!(!super::lower::quad_mask(), "the mode ends with its translation");
        assert_eq!(emitted(position, 0).dxil, plain.dxil, "a plain translation after a masked one");
        validate(&plain.dxil);
        validate(&masked.dxil);
    }
}

/// The plain translations after masked ones are byte for byte what they were.
#[test]
fn plain_translations_do_not_change_after_a_masked_one() {
    let before = [emitted(false, 0).dxil, emitted(true, 0).dxil];
    let _ = super::lower::with_quad_mask(|| (emitted(false, 0), emitted(true, 0x1450)));
    assert_eq!([emitted(false, 0).dxil, emitted(true, 0).dxil], before);
}

/// The masked form of a program the console tests depth before never gets
/// D3D12's forced early depth test: it would write depth for the pixels the
/// mask discards. The plain form keeps it (with the switch on).
#[test]
fn a_masked_translation_has_no_forced_early_depth() {
    let early = |masked: bool| {
        with_early_depth(|| {
            let lower = || {
                let bytes = container(false);
                let c = Container::parse(&bytes).unwrap();
                let native = native(0x1450);
                let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
                let st = structure::structure(&p).unwrap();
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
                let io = io::raise(&p, &native).unwrap();
                let outputs = super::signature(c.part(FourCC::OSG1).unwrap().data).unwrap();
                super::lower::lower(&super::lower::Parts {
                    native: &native,
                    p: &p,
                    st: &st,
                    io: &io,
                    res: &res,
                    inputs: vec![],
                    outputs,
                    prims: vec![],
                    mesh_stride: 0,
                })
                .unwrap()
                .early_depth
            };
            if masked { super::lower::with_quad_mask(lower) } else { lower() }
        })
    };
    assert!(early(false), "plain: given");
    assert!(!early(true), "masked: the late test");
}

/// A vertex shader that passes POSITION through as SV_Position.
fn position_vs() -> HostShader {
    use super::bitcode::{Attr, Term};
    let mut vs = super::shader::Shader::new(false);
    vs.inputs = vec![SigElement { interp: 0, ..element("POSITION", 0, 0) }];
    vs.outputs = vec![element("SV_Position", 3, 4)];
    let b = vs.entry;
    for col in 0..4 {
        let args = [vs.m.i32(0), vs.m.i32(0), vs.m.i8(col), vs.m.undef(vs.t.i32)];
        let v = vs.op(b, "loadInput.f32", Attr::ReadNone, vs.t.f32, 4, &args);
        let args = [vs.m.i32(0), vs.m.i32(0), vs.m.i8(col), v];
        vs.op(b, "storeOutput.f32", Attr::NoUnwind, vs.t.void, 5, &args);
    }
    vs.m.terminate(b, Term::Ret);
    HostShader {
        stage: HwStage::Vs,
        dxil: vs.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        written: Default::default(),
    }
}

/// On a device: a triangle over the whole 8x8 target under each mask draws
/// exactly the pixels whose bit (x & 1) | (y & 1) << 1 is set: the
/// console's 0xffff00000000ffff (first and last pixel of each quad) is a
/// checkerboard, 0xffff one pixel in four.
#[test]
fn a_masked_draw_leaves_out_the_pixels_of_its_quads() {
    use super::host::{Draw, Host, Root};
    let Some(host) = Host::new(false).or_else(|_| Host::new(true)).ok() else {
        eprintln!("no SM 6.6 device; skipped");
        return;
    };
    for position in [false, true] {
        let ps = super::lower::with_quad_mask(|| emitted(position, 0));
        let vs = position_vs();
        validate(&vs.dxil);
        let (root, pso) = host.pipeline(&vs, &ps).unwrap();
        let at = mask_dword(&ps).unwrap() as usize;
        let vertices = [-1.0f32, -1.0, 0.5, 1.0, -1.0, 3.0, 0.5, 1.0, 3.0, -1.0, 0.5, 1.0];
        for mask in [0b1001u32, 0b0001, 0b1110, 0b0110, 0b1111, 0] {
            let mut constants = vec![0u32; ps.user_data_dwords() as usize];
            constants[at] = mask;
            let d = Draw {
                roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(constants))],
                textures: &[],
                samplers: &[],
                vertices: &vertices,
                stride: 16,
                size: (8, 8),
                mesh_groups: 0,
            };
            let texels = host.draw(&root, &pso, &d).unwrap();
            for (i, t) in texels.iter().enumerate() {
                let (x, y) = (i % 8, i / 8);
                let drawn = mask >> ((x & 1) | (y & 1) << 1) & 1 != 0;
                let want = if drawn { 1.0 } else { 0.0 };
                assert_eq!(t[0], want, "mask {mask:#06b}, pixel ({x}, {y}), position declared {position}");
            }
        }
    }
}
