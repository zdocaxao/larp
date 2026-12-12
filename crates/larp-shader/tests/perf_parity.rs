use std::time::Instant;

use larp_shader::dxbc::{Container, FourCC, Part};
use larp_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use larp_shader::{emit, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const VCC_LO: u32 = 106;
const EXEC_LO: u32 = 126;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_add_i32(sdst: u8, src0: u8, src1: u8) -> u32 {
    0x8000_0000 | 0x02 << 23 | (sdst as u32) << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cmp_lt_i32(src0: u8, src1: u8) -> u32 {
    0xBF00_0000 | 0x04 << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cmp_eq_u32(src0: u8, src1: u8) -> u32 {
    0xBF00_0000 | 0x06 << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cbranch_scc0(rel: i16) -> u32 {
    0xBF80_0000 | 0x04 << 16 | (rel as u16) as u32
}

const fn s_cbranch_scc1(rel: i16) -> u32 {
    0xBF80_0000 | 0x05 << 16 | (rel as u16) as u32
}

const fn s_cbranch_execz(rel: i16) -> u32 {
    0xBF80_0000 | 0x08 << 16 | (rel as u16) as u32
}

const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
}

const fn s_or_exec(s: u32) -> u32 {
    0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
}

const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
}

const fn s_or_exec64(s: u32) -> u32 {
    0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
    (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
    ]
}

const fn v_cmp_eq_v0(k: u32) -> u32 {
    0x7C00_0000 | 0xC2 << 17 | (128 + k)
}

const fn buffer_load_dword(vdata: u8, vaddr: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x0C << 18 | 1 << 12 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

fn build_compute(body: &[u32], threads: [u32; 3], wave64: bool) -> NativeProgram {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, i as u16));
    }
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn build_pixel(wave64: bool) -> (NativeProgram, Vec<u8>) {
    let mut words = Vec::new();
    // v_mbcnt_lo_u32_b32 v4, -1, 0
    words.extend_from_slice(&vop3(0x365, 4, 193, 128, 128));
    if wave64 {
        // v_mbcnt_hi_u32_b32 v4, -1, v4
        words.extend_from_slice(&vop3(0x366, 4, 193, 256 + 4, 128));
    }
    // v_cvt_f32_u32 v4, v4; v_mul_f32 v4, v4, 0.5; exp mrt0 v4,v4,v4,v4 done vm
    words.push(vop1(0x006, 4, 256 + 4));
    words.push(vop2(0x08, 4, 4, 240));
    words.extend_from_slice(&[0xF800_180F, 0x0404_0404, S_ENDPGM]);

    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64,
        vgprs: 8,
        layout: Vec::new(),
        used: Vec::new(),
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask: 0xf,
            patches: Vec::new(),
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let mut osg1 = Vec::new();
    osg1.extend_from_slice(&1u32.to_le_bytes()); // count
    osg1.extend_from_slice(&8u32.to_le_bytes()); // base
    osg1.extend_from_slice(&0u32.to_le_bytes()); // stream
    osg1.extend_from_slice(&40u32.to_le_bytes()); // name_at
    osg1.extend_from_slice(&0u32.to_le_bytes()); // index
    osg1.extend_from_slice(&66u32.to_le_bytes()); // kind = SV_Target
    osg1.extend_from_slice(&3u32.to_le_bytes()); // comp = float
    osg1.extend_from_slice(&0u32.to_le_bytes()); // register
    osg1.extend_from_slice(&0xFu32.to_le_bytes()); // mask
    osg1.extend_from_slice(&0u32.to_le_bytes()); // min_prec
    osg1.extend_from_slice(b"SV_Target\0");
    (native, osg1)
}

fn translate_fixture(native: &NativeProgram, osg1: &[u8]) -> emit::HostShader {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    let parts = if osg1.is_empty() {
        Vec::new()
    } else {
        vec![Part {
            fourcc: FourCC::OSG1,
            offset: 0,
            data: osg1,
        }]
    };
    let c = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts,
        raw: &[],
    };
    emit::emit(&c, native, &p, &st, &io, &res).expect("emit")
}

fn fixtures() -> Vec<(&'static str, u32, NativeProgram, Vec<u8>)> {
    // 1. Wave32 loop + branch + buffer load + cndmask + VALU
    let mut cs_w32_loop = Vec::new();
    cs_w32_loop.push(s_mov_b32(12, 128)); // s12 = 0
    cs_w32_loop.push(vop1(0x001, 0, 128)); // v0 = 0
    let loop_start = cs_w32_loop.len();
    cs_w32_loop.extend_from_slice(&buffer_load_dword(5, 0, 8, 0));
    cs_w32_loop.push(vop2(0x03, 0, 5, 256 + 1)); // v_add_f32 v0, v1, v5
    cs_w32_loop.push(vop2(0x08, 0, 0, 256 + 2)); // v_mul_f32 v0, v2, v0
    cs_w32_loop.push(v_cmp_eq_v0(0));
    cs_w32_loop.push(vop2(0x01, 0, 3, 256 + 0)); // v_cndmask_b32 v0, v0, v3, vcc
    cs_w32_loop.push(s_add_i32(12, 12, 129));
    cs_w32_loop.push(s_cmp_lt_i32(12, 136));
    let rel = -((cs_w32_loop.len() - loop_start + 1) as i16);
    cs_w32_loop.push(s_cbranch_scc1(rel));

    // 2. Wave32 per-lane skip + descriptor join
    let mut cs_w32_skip = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
    cs_w32_skip.extend_from_slice(&s_load_dwordx4(8, 4));
    cs_w32_skip.push(s_or_exec(20));
    cs_w32_skip.push(vop2(0x03, 0, 2, 256 + 1));

    // 3. Wave64 per-lane skip + descriptor join + readfirstlane
    let mut cs_w64_skip = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
    cs_w64_skip.extend_from_slice(&s_load_dwordx4(8, 4));
    cs_w64_skip.push(s_or_exec64(20));
    cs_w64_skip.extend_from_slice(&vop3(0x365, 5, 193, 128, 128));
    cs_w64_skip.extend_from_slice(&vop3(0x366, 5, 193, 256 + 5, 128));
    cs_w64_skip.push(vop2(0x25, 0, 5, 256 + 1)); // v_add_nc_u32

    // 4. Wave64 early-out -> trailing s_endpgm (tests lazy forms[1] when forms[0] succeeds)
    let mut cs_w64_early = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(8)];
    cs_w64_early.extend_from_slice(&vop3(0x365, 5, 193, 128, 128));
    cs_w64_early.extend_from_slice(&vop3(0x366, 5, 193, 256 + 5, 128));
    cs_w64_early.push(vop2(0x03, 0, 5, 256 + 1));
    cs_w64_early.push(s_or_exec64(20));

    // 5. Large Wave32 compute (600+ insts across branches)
    let mut cs_w32_large = vec![vop1(0x001, 0, 256 + 1)];
    for k in 0..150u8 {
        let r = (k % 8) + 4;
        cs_w32_large.push(vop2(0x03, r, 1, 256 + u16::from((r + 1) % 8 + 4)));
        cs_w32_large.push(vop2(0x08, r, 2, 256 + u16::from(r)));
        cs_w32_large.push(vop2(0x1B, r, 3, 256 + u16::from(r)));
        if k % 15 == 0 {
            cs_w32_large.push(s_cmp_eq_u32(0, 128));
            cs_w32_large.push(s_cbranch_scc0(2));
            cs_w32_large.extend_from_slice(&buffer_load_dword(0, r, 8, 0));
        }
    }

    // 6. Large Wave64 compute (600+ insts with wave64 skips + cross-lane)
    let mut cs_w64_large = vec![vop1(0x001, 0, 256 + 1)];
    for k in 0..120u8 {
        let r = (k % 8) + 4;
        cs_w64_large.push(vop2(0x03, r, 1, 256 + u16::from((r + 1) % 8 + 4)));
        cs_w64_large.push(vop2(0x08, r, 2, 256 + u16::from(r)));
        if k % 20 == 0 {
            cs_w64_large.push(v_cmp_eq_v0(0));
            cs_w64_large.push(s_and_saveexec_vcc64(20));
            cs_w64_large.push(s_cbranch_execz(2));
            cs_w64_large.extend_from_slice(&buffer_load_dword(0, r, 8, 0));
            cs_w64_large.push(s_or_exec64(20));
        }
    }

    let (ps32, osg32) = build_pixel(false);
    let (ps64, osg64) = build_pixel(true);

    vec![
        ("cs_w32_loop", 32, build_compute(&cs_w32_loop, [64, 1, 1], false), Vec::new()),
        ("cs_w32_skip_join", 32, build_compute(&cs_w32_skip, [32, 1, 1], false), Vec::new()),
        ("cs_w64_skip_join_h32", 32, build_compute(&cs_w64_skip, [64, 1, 1], true), Vec::new()),
        ("cs_w64_skip_join_h64", 64, build_compute(&cs_w64_skip, [64, 1, 1], true), Vec::new()),
        ("cs_w64_early_out_h32", 32, build_compute(&cs_w64_early, [64, 1, 1], true), Vec::new()),
        ("cs_w32_large", 32, build_compute(&cs_w32_large, [64, 1, 1], false), Vec::new()),
        ("cs_w64_large_h32", 32, build_compute(&cs_w64_large, [64, 1, 1], true), Vec::new()),
        ("ps_w32_lane", 32, ps32, osg32),
        ("ps_w64_lane", 32, ps64, osg64),
    ]
}

#[test]
fn wave32_and_wave64_dxil_parity() {
    const EXPECTED: &[(&str, usize, &str)] = &[
        ("cs_w32_loop", 2448, "1079d43d3af897b349176d0246edad4408e5841ea4878320296aeb87580c8278"),
        ("cs_w32_skip_join", 2692, "3153dc37ecbe9654c653e5d25a47db3f0ade69a043192881ffa637e7663df36b"),
        ("cs_w64_skip_join_h32", 2668, "56742bcc9feb6ab3dbd6eb5e3cf812db8b436a981a8228efd8902b75df686863"),
        ("cs_w64_skip_join_h64", 2684, "4a9e172ab5104d33ab528ebf243aeafbe1661c2fb5bb8914502418bda4fd137d"),
        ("cs_w64_early_out_h32", 2644, "33149e78cf7142aa5ab7bf8961321d87123560681d966618eb02675e3ae5aa39"),
        ("cs_w32_large", 4752, "6677ed8828430997ca45a68c662c7a79cb5d93d21b1c8e4661b3542468e83bff"),
        ("cs_w64_large_h32", 3528, "6058178501c058a24a2899316386285d14c13273503990b5e88f2b8856dd624a"),
        ("ps_w32_lane", 1490, "cf05ef3807229852d1c12e720467ebf4c373add6c2691b7430f4629733faf84d"),
        ("ps_w64_lane", 1498, "b150d01cc63218a0db163038fd252741129f49c991ec751ff7f482e2f9f6064b"),
    ];
    let mut failures = Vec::new();
    for ((name, host_wave, native, osg1), &(exp_name, exp_len, exp_hash)) in
        fixtures().into_iter().zip(EXPECTED)
    {
        assert_eq!(name, exp_name);
        emit::set_host_max_wave(host_wave);
        let shader = translate_fixture(&native, &osg1);
        let hash = blake3::hash(&shader.dxil);
        let hex = hash.to_hex();
        println!("PARITY {name}: len={} blake3={hex}", shader.dxil.len());
        if shader.dxil.len() != exp_len || hex.as_str() != exp_hash {
            failures.push(format!(
                "{name}: got len={} blake3={hex}, expected len={exp_len} blake3={exp_hash}",
                shader.dxil.len()
            ));
        }
    }
    assert!(failures.is_empty(), "DXIL drift:\n{}", failures.join("\n"));
}

#[test]
#[ignore = "benchmark"]
fn benchmark_end_to_end_wave32_and_wave64() {
    let cases = fixtures();
    let iters = 80usize;
    let t0 = Instant::now();
    let mut total_bytes = 0usize;
    for _ in 0..iters {
        for (_, host_wave, native, osg1) in &cases {
            emit::set_host_max_wave(*host_wave);
            let shader = std::hint::black_box(translate_fixture(native, osg1));
            total_bytes += shader.dxil.len();
        }
    }
    let dt = t0.elapsed();
    println!(
        "END_TO_END ({iters} x {} shaders): {:.2} ms ({:.2} us/shader, {total_bytes} bytes)",
        cases.len(),
        dt.as_secs_f64() * 1e3,
        dt.as_secs_f64() * 1e6 / (iters * cases.len()) as f64,
    );
}
