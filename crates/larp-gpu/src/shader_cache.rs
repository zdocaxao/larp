//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding (`VSH2`) of [`HostShader`] and [`NativeMeta`]:
//! a field added to either must be added to `encode_entry` and `decode_entry` too
//! (entries of older builds are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use larp_pipeline::{Cache, CacheKey, Converter};
use larp_shader::emit::{self, HostShader, StaticSampler, UserData};
use larp_shader::native::StageIo;
use larp_shader::resource::RootIndexedView;
use larp_shader::{Container, FourCC, HwStage, NativeProgram, ResourceType, RootType, UsedResource};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Flushes any pending async shader cache writes to disk.
pub(crate) fn end() {
    if let Some(cache) = CACHE.get() {
        cache.flush();
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `LARP_` switch a translation reads, `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in larp_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then), whether AMD BVH atomic fences are active, and the
        // switches whose default depends on the host (`LARP_HEAP_FIRST_LANE`,
        // `LARP_COHERENT_VIEWS`, `LARP_LOOP_EXIT`, `LARP_JOIN_EDGES`) as this
        // host takes them, and `LARP_DEFER_DISCARDS` as read: their names in
        // `SWITCHES` below see only what the environment says. And the
        // NVIDIA float forms (`LARP_HOST_FLOAT`), which are 0 on any other
        // host.
        hash.update(&[
            u8::from(larp_shader::emit::host_uses_wave32()),
            u8::from(larp_shader::emit::bvh_fences_enabled()),
            u8::from(larp_shader::emit::heap_first_lane_enabled()),
            u8::from(larp_shader::emit::coherent_views_enabled()),
            u8::from(larp_shader::emit::loop_exit()),
            u8::from(larp_shader::emit::join_edges()),
            u8::from(larp_shader::emit::defer_pixel_discards()),
            // Whether functions return from one block (under Wine).
            u8::from(larp_shader::emit::single_return()),
        ]);
        hash.update(&larp_shader::emit::host_float_bits().to_le_bytes());
        // And whether the host is NVIDIA's, whose graphics stages read user
        // data at rows the driver cannot know (`larp_shader::emit::USER_ZERO`).
        hash.update(&[u8::from(larp_shader::emit::host_nvidia())]);
        // And whether pixel shaders keep the console's own waterfall loops (Windows RDNA 1),
        // separating enabled vs. disabled translations within the same build (even when
        // `LARP_PS_KEEP_WATERFALL` is unset and resolved from the host default). Adding
        // `LARP_PS_KEEP_WATERFALL` to `SWITCHES` and modifying `larp-shader` sources already
        // gives every host a fresh cache identity once.
        if larp_shader::emit::ps_keep_waterfall_enabled() {
            hash.update(b"ps_keep_waterfall");
        }
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        // This hashes their raw text only. A switch read with
        // `larp_core::switch`'s words also has its resolved value hashed
        // above, because those words are not among the translator's sources.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And `LARP_NO_LIVE_QUADS` as it comes out on this host, an AMD card's default
        // included (the host device is made by now, as for the fences above): nothing when
        // it takes no program, so the keys of other hosts stay as they were.
        if let Some(value) = larp_shader::emit::no_live_quads_key() {
            hash.update(b"LARP_NO_LIVE_QUADS=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// Compact native-program metadata stored in `VSH2` alongside [`HostShader`] so
/// warm shader-cache hits perform zero `zlib_rs` decompression and zero GFX10 ISA decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeMeta {
    pub(crate) used: Vec<UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) depth_first: bool,
    pub(crate) diag: Option<(u32, [u32; 3])>,
}

struct CachedEntry {
    shader: HostShader,
    meta: NativeMeta,
    code_key: Option<(u32, u64)>,
    /// What the rules' scoped tags read of the program ([`emit::ProgramFacts`]).
    facts: emit::ProgramFacts,
    rules: [u8; 32],
}

/// What [`cached_with`] translates on a miss: the translation, its metadata, and what
/// [`emit::rules_for_with_code`] needs to check the entry's rules on a hit.
type Translated = (HostShader, NativeMeta, Option<(u32, u64)>, emit::ProgramFacts, [u8; 32]);

/// Single-pass inspection of a console program's GFX10 ISA for buffer, raw-address,
/// and image stores/atomics.
pub(crate) fn inspect_stores(program: &NativeProgram) -> (bool, bool, bool) {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let (mut stores, mut by_addr, mut images) = (false, false, false);
    for i in &code {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    stores = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    stores = true;
                    by_addr = true;
                }
            }
            Encoding::Sop1 => {
                if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) {
                    stores = true;
                    by_addr = true;
                }
            }
            Encoding::Mimg => {
                if name.is_none_or(|n| n.contains("store") || n.contains("atomic")) {
                    images = true;
                }
            }
            _ => {}
        }
        if stores && by_addr && images {
            break;
        }
    }
    (stores, by_addr, images)
}

pub(crate) fn depth_first_of(programs: &[NativeProgram]) -> bool {
    programs.iter().any(|p| {
        matches!(
            (p.stage, &p.io),
            (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
                if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0
        )
    })
}

pub(crate) fn native_meta(programs: &[NativeProgram], diag: Option<(u32, [u32; 3])>) -> NativeMeta {
    let (mut stores, mut stores_by_address, mut stores_images) = if programs.is_empty() {
        (true, true, true)
    } else {
        (false, false, false)
    };
    for p in programs {
        let (s, sa, si) = inspect_stores(p);
        stores |= s;
        stores_by_address |= sa;
        stores_images |= si;
        if stores && stores_by_address && stores_images {
            break;
        }
    }
    let threads = programs.iter().find_map(|p| match p.io {
        StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let depth_first = depth_first_of(programs);
    let used = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))
        .map(|p| p.used.clone())
        .unwrap_or_default();
    NativeMeta {
        used,
        stores,
        stores_by_address,
        stores_images,
        threads,
        depth_first,
        diag,
    }
}

/// The translation and native metadata of a console shader container, from the
/// cache when there is one.
pub(crate) fn host_shader(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
) -> Result<(HostShader, NativeMeta), String> {
    translation(container, full_hash, "shader.dxil", false)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
) -> Result<(HostShader, NativeMeta), String> {
    translation(container, full_hash, "shader-quad-mask.dxil", true)
}

fn translate_cold(
    c: &Container<'_>,
    hash64: u64,
    quad_masked: bool,
    with_diag: bool,
) -> Result<Translated, String> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or_else(|| larp_shader::ShaderError::Malformed("no DXIL part").to_string())?;
    let programs = larp_shader::native_programs(dxil.data).map_err(|e| e.to_string())?;
    let native = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
        .ok_or_else(|| {
            larp_shader::ShaderError::Unsupported {
                offset: 0,
                what: "a container without a vertex, pixel, compute or mesh program",
            }
            .to_string()
        })?;
    let code_key = u32::try_from(native.code.len())
        .ok()
        .map(|len| (len, emit::code_key(&native.code)));
    let facts = emit::ProgramFacts::of(Some(native));
    let rules = emit::rules_for_with_code(c, hash64, code_key, facts);
    let (shader, diag) =
        emit::translate_native(c, hash64, native, quad_masked, with_diag).map_err(|e| e.to_string())?;
    let meta = native_meta(&programs, diag);
    Ok((shader, meta, code_key, facts, rules))
}

fn translation(
    container: &[u8],
    full_hash: Option<&[u8; 32]>,
    id: &'static str,
    quad_masked: bool,
) -> Result<(HostShader, NativeMeta), String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let hash64 = match full_hash {
        Some(h) if c.raw.len() == container.len() => {
            u64::from_be_bytes(h[..8].try_into().expect("8 bytes"))
        }
        _ => emit::container_hash(&c),
    };
    let with_diag = cfg!(feature = "diagnostics") && !quad_masked;
    match CACHE.get() {
        Some(cache) => cached_with(
            cache,
            id,
            build(),
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics_hash(hash64),
            &c,
            hash64,
            container,
            || translate_cold(&c, hash64, quad_masked, with_diag),
        ),
        None => {
            let (shader, meta, _, _, _) = translate_cold(&c, hash64, quad_masked, with_diag)?;
            Ok((shader, meta))
        }
    }
}

struct KeyConverter {
    id: &'static str,
}

impl Converter for KeyConverter {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        // Version 2 was VSH1 (HostShader only; required XBCH inflate + ISA decode on hits).
        // Version 3 was VSH2 (HostShader + compact NativeMeta + code rule verification).
        // Version 4 keeps the program's `ProgramFacts` with it, for the scoped rule tags.
        4
    }
    fn convert(&self, _input: &[u8]) -> anyhow::Result<Vec<u8>> {
        unreachable!("shader cache streams inputs via get_or_insert_with")
    }
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them.
#[allow(clippy::too_many_arguments)]
fn cached_with(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    c: &Container<'_>,
    hash64: u64,
    container: &[u8],
    translate_fn: impl FnOnce() -> Result<Translated, String>,
) -> Result<(HostShader, NativeMeta), String> {
    let static_rules = emit::static_rules_for(c, hash64);
    let wave_byte = [u8::from(wave32)];
    let diag_byte = [u8::from(diagnostics)];
    let key = CacheKey::from_parts(
        &KeyConverter { id },
        &[build, &wave_byte, &diag_byte, &static_rules, container],
    );
    let path = cache.path_for(&key);
    let ((shader, meta), hit) = cache
        .get_or_insert_with(
            &key,
            |bytes| {
                let entry = decode_entry(bytes)?;
                let expected = emit::rules_for_with_code(c, hash64, entry.code_key, entry.facts);
                (entry.rules == expected).then_some((entry.shader, entry.meta))
            },
            || {
                let (shader, meta, code_key, facts, rules) = translate_fn().map_err(anyhow::Error::msg)?;
                let bytes = {
                    let _zone = larp_tracy::zone!("shader cache: encode");
                    encode_entry(&shader, &meta, code_key, facts, &rules)
                };
                Ok(((shader, meta), bytes))
            },
        )
        .map_err(|e| format!("{e:#}"))?;
    let (counter, what) = if hit {
        (&HITS, "from the cache")
    } else {
        (&MISSES, "translated and cached")
    };
    counter.fetch_add(1, Ordering::Relaxed);
    tracing::trace!(path = %path.display(), "shader cache: {what}");
    Ok((shader, meta))
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

fn resource_code(k: ResourceType) -> u32 {
    match k {
        ResourceType::Srv => 0,
        ResourceType::Sampler => 1,
        ResourceType::Cbv => 2,
        ResourceType::Uav => 3,
        ResourceType::Other(x) => 4 + u32::from(x),
    }
}

fn resource_type(code: u32) -> Option<ResourceType> {
    match code {
        0 => Some(ResourceType::Srv),
        1 => Some(ResourceType::Sampler),
        2 => Some(ResourceType::Cbv),
        3 => Some(ResourceType::Uav),
        x => u8::try_from(x - 4).ok().map(ResourceType::Other),
    }
}

/// Little-endian words and length-prefixed lists (`VSH2`: [`HostShader`] + [`NativeMeta`] + rule verification).
fn encode_entry(
    s: &HostShader,
    meta: &NativeMeta,
    code_key: Option<(u32, u64)>,
    facts: emit::ProgramFacts,
    rules: &[u8; 32],
) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }

    let flags = u32::from(meta.stores)
        | (u32::from(meta.stores_by_address) << 1)
        | (u32::from(meta.stores_images) << 2)
        | (u32::from(meta.depth_first) << 3)
        | (u32::from(meta.threads.is_some()) << 4)
        | (u32::from(meta.diag.is_some()) << 5)
        | (u32::from(code_key.is_some()) << 6)
        | (u32::from(facts.bits()) << 8);
    word(&mut out, flags);
    if let Some(threads) = meta.threads {
        for n in threads {
            word(&mut out, n);
        }
    }
    if let Some((kills, lane_reads)) = meta.diag {
        word(&mut out, kills);
        for n in lane_reads {
            word(&mut out, n);
        }
    }
    if let Some((len, fnv)) = code_key {
        word(&mut out, len);
        out.extend(fnv.to_le_bytes());
    }
    out.extend_from_slice(rules);
    word(&mut out, meta.used.len() as u32);
    for u in &meta.used {
        word(&mut out, resource_code(u.kind));
        word(&mut out, root_code(u.root));
        word(&mut out, u.table_offset_dwords);
        word(&mut out, u.lower_bound);
        word(&mut out, u.stride);
        let packed =
            u32::from(u.dwords) | (u32::from(u.user_data) << 8) | (u32::from(u.slot) << 16);
        word(&mut out, packed);
    }
    out
}

fn decode_entry(bytes: &[u8]) -> Option<CachedEntry> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn qword(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }

    let flags = r.word()?;
    if flags & !0x1F7F != 0 {
        return None;
    }
    let facts = emit::ProgramFacts::from_bits((flags >> 8) as u8)?;
    let threads = if flags & (1 << 4) != 0 {
        Some([r.word()?, r.word()?, r.word()?])
    } else {
        None
    };
    let diag = if flags & (1 << 5) != 0 {
        Some((r.word()?, [r.word()?, r.word()?, r.word()?]))
    } else {
        None
    };
    let code_key = if flags & (1 << 6) != 0 {
        Some((r.word()?, r.qword()?))
    } else {
        None
    };
    let rules: [u8; 32] = r.take(32)?.try_into().ok()?;
    let n = r.word()? as usize;
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let kind = resource_type(r.word()?)?;
        let root = root_type(r.word()?);
        let table_offset_dwords = r.word()?;
        let lower_bound = r.word()?;
        let stride = r.word()?;
        let packed = r.word()?;
        if packed >> 24 != 0 {
            return None;
        }
        used.push(UsedResource {
            kind,
            root,
            table_offset_dwords,
            lower_bound,
            stride,
            dwords: packed as u8,
            user_data: (packed >> 8) as u8,
            slot: (packed >> 16) as u8,
        });
    }

    r.0.is_empty().then_some(CachedEntry {
        shader: HostShader {
            stage,
            dxil,
            user_data,
            samplers,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views,
            half_views,
            half_accesses,
            lds_meetings,
            constant_reads,
            slot_views,
        },
        meta: NativeMeta {
            used,
            stores: flags & 1 != 0,
            stores_by_address: flags & (1 << 1) != 0,
            stores_images: flags & (1 << 2) != 0,
            threads,
            depth_first: flags & (1 << 3) != 0,
            diag,
        },
        code_key,
        facts,
        rules,
    })
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate_fn: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        let c = Container::parse(container).unwrap();
        let h = emit::container_hash(&c);
        cached_with(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics_hash(h),
            &c,
            h,
            container,
            || {
                let shader = translate_fn(container)?;
                let meta = NativeMeta {
                    used: Vec::new(),
                    stores: false,
                    stores_by_address: false,
                    stores_images: false,
                    threads: None,
                    depth_first: false,
                    diag: None,
                };
                Ok((shader, meta, None, emit::ProgramFacts::from_bits(0).expect("no facts"), [0; 32]))
            },
        )
        .expect("load shader translation")
        .0
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    cache.wait_for_writes_for_test();
    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../larp-shader/tests/page_boundaries/page_boundary_input.rs"]
mod test_input;

#[cfg(test)]
mod tests {
    use super::*;
    use super::test_input;
    use std::sync::atomic::AtomicUsize;

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "larp-vsh2-{tag}-{}-{nonce}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn corrupt_xbch_container(unpacked: u64) -> Vec<u8> {
        let write_u32 = |buf: &mut [u8], at: usize, v: u32| {
            buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
        };
        const DXIL_PART: usize = 36;
        const PART_DATA: usize = DXIL_PART + 8;
        const XDAT: usize = PART_DATA + 24;
        const NATIVE_BLOB: usize = XDAT + 24;
        let junk_zlib = [0xFFu8; 16];
        let mut c = vec![0u8; NATIVE_BLOB];
        c[..4].copy_from_slice(b"DXBC");
        write_u32(&mut c, 20, 1);
        write_u32(&mut c, 28, 1);
        write_u32(&mut c, 32, DXIL_PART as u32);
        c[DXIL_PART..DXIL_PART + 4].copy_from_slice(b"DXIL");
        write_u32(&mut c, PART_DATA, 0x50066);
        c[PART_DATA + 8..PART_DATA + 12].copy_from_slice(b"DXIL");
        write_u32(&mut c, PART_DATA + 12, 0x106);
        c[XDAT..XDAT + 4].copy_from_slice(b"XDAT");
        write_u32(&mut c, XDAT + 4, 1);
        write_u32(&mut c, XDAT + 8, 0x24);
        write_u32(&mut c, XDAT + 12, 0x0d);
        write_u32(&mut c, XDAT + 16, (NATIVE_BLOB - PART_DATA) as u32);
        write_u32(&mut c, XDAT + 20, (24 + junk_zlib.len()) as u32);
        c.extend(b"XBCH");
        c.extend(3_u32.to_le_bytes());
        c.extend((junk_zlib.len() as u64).to_le_bytes());
        c.extend(unpacked.to_le_bytes());
        c.extend_from_slice(&junk_zlib);
        let size = c.len().next_multiple_of(4);
        c.resize(size, 0);
        write_u32(&mut c, 24, size as u32);
        write_u32(&mut c, DXIL_PART + 4, (size - PART_DATA) as u32);
        write_u32(&mut c, PART_DATA + 4, ((size - PART_DATA) / 4) as u32);
        c
    }

    fn sample_shader_and_meta() -> (HostShader, NativeMeta) {
        let shader = HostShader {
            stage: HwStage::Ps,
            dxil: vec![1, 2, 3, 4, 5],
            user_data: vec![
                UserData { index: 0, slot: 1, root: RootType::Constants, dword: 2 },
                UserData { index: 3, slot: 2, root: RootType::Other(7), dword: 0 },
            ],
            samplers: vec![[1, 2, 3, 4]],
            static_samplers: vec![StaticSampler::from_words([0x1122_3344, 0x5566_7788, 0, 0])],
            root_cbvs: vec![0, 2],
            root_srvs: vec![1],
            root_uavs: vec![3],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 0,
                constant_dword: 4,
                byte_offset: 32,
                shift: 5,
            }],
            half_views: vec![(2, 8)],
            half_accesses: 3,
            lds_meetings: [4, 2],
            constant_reads: vec![(0, 1, 64, 1)],
            slot_views: vec![(1, 0), (2, u32::MAX)],
        };
        let meta = NativeMeta {
            used: vec![
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 4,
                    lower_bound: 0,
                    stride: 16,
                    dwords: 8,
                    user_data: 2,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Other(9),
                    root: RootType::ResourceHeap,
                    table_offset_dwords: 0,
                    lower_bound: 3,
                    stride: 0,
                    dwords: 4,
                    user_data: 0,
                    slot: 5,
                },
            ],
            stores: true,
            stores_by_address: false,
            stores_images: true,
            threads: Some([8, 8, 1]),
            depth_first: true,
            diag: Some((7, [1, 2, 3])),
        };
        (shader, meta)
    }

    #[test]
    fn vsh2_encode_decode_round_trips_all_fields() {
        let (shader, meta) = sample_shader_and_meta();
        let code_key = Some((704, 0x38bf_6bf8_a176_2414));
        let rules = [0x5Au8; 32];
        let facts = emit::ProgramFacts::from_bits(0b1_0101).expect("valid facts");
        let encoded = encode_entry(&shader, &meta, code_key, facts, &rules);
        assert_eq!(&encoded[..4], b"VSH2");

        let decoded = decode_entry(&encoded).expect("valid VSH2 must decode");
        assert_eq!(decoded.shader, shader);
        assert_eq!(decoded.meta, meta);
        assert_eq!(decoded.code_key, code_key);
        assert_eq!(decoded.facts, facts);
        assert_eq!(decoded.rules, rules);

        // Corruptions / older headers must be rejected cleanly.
        let mut bad_magic = encoded.clone();
        bad_magic[3] = b'1';
        assert!(decode_entry(&bad_magic).is_none());
        assert!(decode_entry(&encoded[..encoded.len() - 1]).is_none());
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_entry(&trailing).is_none());
    }

    static COUNTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn vsh2_warm_hit_skips_decompression_and_isa_decode() {
        let _guard = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = ScratchDir::new("warm-hit");
        let cache = Cache::open(&dir.0).unwrap();

        // 1) Real compute container with s_endpgm: cold miss -> flush -> warm hit without calling translate.
        let container = test_input::boundary_container(&[0xBF81_0000], 4, 0, [8, 8, 1]);
        let c = Container::parse(&container).unwrap();
        let h = emit::container_hash(&c);
        let b = [0x11u8; 32];

        let before = counts();
        let (shader1, meta1) = cached_with(
            &cache,
            "shader.dxil",
            &b,
            true,
            false,
            &c,
            h,
            &container,
            || translate_cold(&c, h, false, false),
        )
        .unwrap();
        assert_eq!(counts().1, before.1 + 1);
        assert_eq!(meta1.threads, Some([8, 8, 1]));
        assert!(!meta1.stores);

        cache.wait_for_writes_for_test();
        let reopened = Cache::open(&dir.0).unwrap();
        let (shader2, meta2) = cached_with(
            &reopened,
            "shader.dxil",
            &b,
            true,
            false,
            &c,
            h,
            &container,
            || panic!("warm hit must not invoke translate"),
        )
        .unwrap();
        assert_eq!(counts().0, before.0 + 1);
        assert_eq!(shader2, shader1);
        assert_eq!(meta2, meta1);

        // 2) Corrupt-XBCH container with unpacked = 16384 >= 704: any zlib_rs or gfx10::decode call would fail.
        let corrupt = corrupt_xbch_container(16384);
        let cc = Container::parse(&corrupt).unwrap();
        let ch = emit::container_hash(&cc);
        let ck = Some((2048u32, 0xCAFE_BABEu64));
        let facts = emit::ProgramFacts::from_bits(0).expect("no facts");
        let expected_rules = emit::rules_for_with_code(&cc, ch, ck, facts);
        let (sample_shader, sample_meta) = sample_shader_and_meta();
        let vsh2 = encode_entry(&sample_shader, &sample_meta, ck, facts, &expected_rules);

        let key = CacheKey::from_parts(
            &KeyConverter { id: "shader.dxil" },
            &[&b, &[1u8], &[0u8], &emit::static_rules_for(&cc, ch), &corrupt],
        );
        let path = reopened.path_for(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &vsh2).unwrap();

        let (warm_shader, warm_meta) = cached_with(
            &reopened,
            "shader.dxil",
            &b,
            true,
            false,
            &cc,
            ch,
            &corrupt,
            || panic!("warm VSH2 hit touched XBCH or translate"),
        )
        .unwrap();
        assert_eq!(warm_shader, sample_shader);
        assert_eq!(warm_meta, sample_meta);

        // 3) Stale stored rules digest invalidates the entry even on warm path.
        let stale = encode_entry(&sample_shader, &sample_meta, ck, facts, &[0x99u8; 32]);
        std::fs::write(&path, &stale).unwrap();
        let translated = AtomicUsize::new(0);
        let (updated_shader, _) = cached_with(
            &reopened,
            "shader.dxil",
            &b,
            true,
            false,
            &cc,
            ch,
            &corrupt,
            || {
                translated.fetch_add(1, Ordering::Relaxed);
                Ok((sample_shader.clone(), sample_meta.clone(), ck, facts, expected_rules))
            },
        )
        .unwrap();
        assert_eq!(translated.load(Ordering::Relaxed), 1);
        assert_eq!(updated_shader, sample_shader);
        reopened.wait_for_writes_for_test();
    }

    #[test]
    fn vsh2_cold_miss_returns_in_memory_and_persists_in_background() {
        let _guard = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = ScratchDir::new("cold-async");
        let cache = Cache::open(&dir.0).unwrap();
        let container = test_input::boundary_container(&[0xBF81_0000], 2, 0, [4, 4, 1]);
        let c = Container::parse(&container).unwrap();
        let h = emit::container_hash(&c);
        let b = [0x22u8; 32];
        let static_rules = emit::static_rules_for(&c, h);
        let key = CacheKey::from_parts(
            &KeyConverter { id: "shader.dxil" },
            &[&b, &[1u8], &[0u8], &static_rules, &container],
        );
        let path = cache.path_for(&key);

        let (shader, meta) = cached_with(
            &cache,
            "shader.dxil",
            &b,
            true,
            false,
            &c,
            h,
            &container,
            || translate_cold(&c, h, false, false),
        )
        .unwrap();
        assert_eq!(meta.threads, Some([4, 4, 1]));

        // Second lookup immediately succeeds without re-translating (pending map or disk).
        let (shader2, meta2) = cached_with(
            &cache,
            "shader.dxil",
            &b,
            true,
            false,
            &c,
            h,
            &container,
            || panic!("must be served from pending memory or disk"),
        )
        .unwrap();
        assert_eq!(shader2, shader);
        assert_eq!(meta2, meta);

        cache.wait_for_writes_for_test();
        assert!(path.is_file(), "background writer must persist VSH2 file on flush");
        let disk_entry = decode_entry(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk_entry.shader, shader);
        assert_eq!(disk_entry.meta, meta);
    }
}
