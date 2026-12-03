use crate::filesystem::new_file;
use crate::ir::{Answer, Program};
use crate::{checked_source, no_solver, package, read};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::marker::PhantomData;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(deserialize_with = "unique_policy_map")]
    layers: BTreeMap<String, Layer>,
    #[serde(default, deserialize_with = "unique_policy_map")]
    extern_go: BTreeMap<String, String>,
    #[serde(default)]
    stdlib: Vec<String>,
    #[serde(default, deserialize_with = "unique_policy_map")]
    packages: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layer {
    depends_on: Vec<String>,
    effects: Vec<String>,
}

pub fn init(directory: &Path) -> Answer<()> {
    const POLICY: &[u8] =
        b"{\n  \"layers\": {\n    \"app\": {\"depends_on\": [], \"effects\": []}\n  }\n}\n";
    const MAIN: &[u8] =
        b"module main layer app;\n\nfn main() -> Bool effects {} {\n    return true;\n}\n";
    fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    let mut created = Vec::new();
    for (name, contents) in [("policy.json", POLICY), ("main.amber", MAIN)] {
        let path = directory.join(name);
        let result = (|| {
            let mut file = new_file().open(&path)?;
            created.push(path.clone());
            file.write_all(contents)?;
            file.sync_all()
        })();
        if let Err(error) = result {
            for file in created {
                let _ = fs::remove_file(file);
            }
            return Err(format!("{}: {error}", path.display()));
        }
    }
    Ok(())
}

pub(crate) fn unique_policy_map<'de, D, T>(input: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct UniqueMap<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for UniqueMap<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of unique policy entries")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((name, value)) = input.next_entry::<String, T>()? {
                if entries.insert(name.clone(), value).is_some() {
                    return Err(de::Error::custom(format!("duplicate policy entry {name}")));
                }
            }
            Ok(entries)
        }
    }
    input.deserialize_map(UniqueMap(PhantomData))
}

pub fn verification_source(path: &Path) -> Answer<Vec<u8>> {
    pack(path, false, &read)
}

pub fn is_verified(compiler: &Program, source: &[u8]) -> Answer<bool> {
    compiler
        .text_entry("a_verified_source_mode", &[source], &mut no_solver)
        .map(|mode| mode == b"verified")
}

pub fn with_tests(path: &Path) -> Answer<Vec<u8>> {
    pack(path, true, &read)
}

pub fn pack(path: &Path, tests: bool, read: &impl Fn(&Path) -> Answer<Vec<u8>>) -> Answer<Vec<u8>> {
    pack_sources(path, tests, &[], read, &mut |_, _, _| {})
}

pub struct SourceFile {
    pub path: PathBuf,
    pub range: Range<usize>,
    pub bom_bytes: usize,
}

pub fn pack_mapped(
    path: &Path,
    tests: bool,
    virtual_files: &[PathBuf],
    read: &impl Fn(&Path) -> Answer<Vec<u8>>,
) -> Answer<(Vec<u8>, Vec<SourceFile>)> {
    let mut files = Vec::new();
    let source = pack_sources(
        path,
        tests,
        virtual_files,
        read,
        &mut |path, range, bom_bytes| {
            files.push(SourceFile {
                path: path.to_owned(),
                range,
                bom_bytes,
            });
        },
    )?;
    Ok((source, files))
}

fn pack_sources(
    path: &Path,
    tests: bool,
    virtual_files: &[PathBuf],
    read: &impl Fn(&Path) -> Answer<Vec<u8>>,
    on_file: &mut impl FnMut(&Path, Range<usize>, usize),
) -> Answer<Vec<u8>> {
    let directory = match fs::metadata(path) {
        Ok(kind) => kind.is_dir(),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && virtual_files.iter().any(|file| file == path) =>
        {
            false
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if !directory {
        if is_test(path) {
            return Err("E_TEST_FILE: select the owning implementation file or directory".into());
        }
        let mut source = Vec::new();
        append_file(&mut source, path, read, on_file)?;
        if tests {
            append_tests(&mut source, path, virtual_files, read, on_file)?;
        }
        return Ok(source);
    }

    let policy_path = path.join("policy.json");
    let mut policy: Policy = serde_json::from_slice(&read(&policy_path)?)
        .map_err(|error| format!("{}: invalid policy: {error}", policy_path.display()))?;
    let libraries = standard_modules(&mut policy)?;
    let dependencies = package::locked(path, &policy.packages, read)?;
    let mut source = vec![30];
    source.extend(policy_header(&policy)?.bytes());
    source.push(31);

    let entries = fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut modules = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let module = entry.path();
        if module
            .extension()
            .is_none_or(|extension| extension != "amber")
        {
            continue;
        }
        if is_test(&module) {
            if tests {
                let owner = test_owner(&module).ok_or("E_TEST_FILE: expected a UTF-8 file name")?;
                let is_regular = virtual_files.contains(&owner)
                    || fs::symlink_metadata(&owner).is_ok_and(|metadata| metadata.is_file());
                if !is_regular {
                    return Err(format!(
                        "E_TEST_FILE: {} has no implementation file {}",
                        module.display(),
                        owner.display()
                    ));
                }
            }
            continue;
        }
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err(format!("{} must be a regular file", module.display()));
        }
        modules.push(module);
    }
    modules.extend(
        virtual_files
            .iter()
            .filter(|file| file.parent() == Some(path) && !is_test(file))
            .cloned(),
    );
    if modules.is_empty() {
        return Err("project has no Amber modules".into());
    }
    modules.sort();
    modules.dedup();
    for (position, module) in modules.iter().enumerate() {
        if position != 0 {
            source.push(29);
        }
        append_file(&mut source, module, read, on_file)?;
        source.push(b'\n');
        if tests {
            append_tests(&mut source, module, virtual_files, read, on_file)?;
        }
    }
    for module in dependencies {
        source.push(29);
        let start = source.len();
        source.extend_from_slice(module.source.as_bytes());
        on_file(&module.path, start..source.len(), module.bom_bytes);
        source.push(b'\n');
    }
    for module in libraries {
        source.push(29);
        source.extend_from_slice(module);
        source.push(b'\n');
    }
    Ok(source)
}

fn standard_modules(policy: &mut Policy) -> Answer<Vec<&'static [u8]>> {
    let mut names = BTreeSet::new();
    for name in &policy.stdlib {
        if !names.insert(name.as_str()) {
            return Err(format!("E_POLICY: repeated standard module {name}"));
        }
    }
    if names.contains("log_io") {
        names.insert("log");
    }
    if names.contains("trace_io") {
        names.insert("trace");
    }
    if names.contains("sync") || names.contains("task") {
        names.insert("atomic");
    }
    if names.contains("json") || names.contains("log") || names.contains("trace_io") {
        names.insert("json_write");
    }
    if names.contains("cbor") || names.contains("json_write") {
        names.insert("utf8");
    }
    if names.contains("gzip") {
        names.insert("strings");
    }
    if names.contains("mjpeg_containers") {
        names.insert("avi");
        names.insert("mp4");
    }
    if names.contains("avi") {
        names.insert("avi_data");
        names.insert("avi_headers");
        names.insert("mjpeg");
    }
    if names.contains("avi_data") || names.contains("avi_headers") {
        names.insert("riff");
    }
    if names.contains("vp8_containers") {
        names.insert("ivf");
        names.insert("mp4");
        names.insert("vp8_video");
        names.insert("webm");
    }
    if names.contains("vp9_frame") {
        names.insert("vp9_header");
        names.insert("byteorder");
    }
    if names.contains("vp9_entropy") {
        names.insert("vp8_bool");
    }
    if names.contains("vp9_header") || names.contains("vp9_entropy") {
        names.insert("av1_bits");
    }
    if names.contains("avi_writer") {
        names.insert("mjpeg");
        names.insert("riff");
    }
    if names.contains("webp_vp8") {
        names.insert("vp8");
        names.insert("riff");
    }
    if names.contains("riff") {
        names.insert("byteorder");
    }
    if names.contains("webp_animation") {
        names.insert("webp");
        names.insert("webp_canvas");
        names.insert("riff");
        names.insert("byteorder");
    }
    if names.contains("av1_containers") {
        names.insert("av1_video_packets");
        names.insert("ivf");
        names.insert("mp4");
        names.insert("webm");
    }
    if names.contains("ivf") || names.contains("video_nal") || names.contains("vp9_packet") {
        names.insert("byteorder");
    }
    if names.contains("webm") {
        names.insert("webm_track");
    }
    if names.contains("webm_track") {
        names.insert("ebml");
    }
    if names.contains("webp_canvas") {
        names.insert("webp_math");
    }
    if names.contains("webp") {
        names.insert("vp8_pixels");
        names.insert("webp_alpha");
        names.insert("webp_color");
    }
    if names.contains("webp_alpha") || names.contains("webp_color") {
        names.insert("vp8_predict");
        names.insert("webp_math");
    }
    if names.contains("vp8_video") {
        names.insert("vp8_pixels");
        names.insert("vp8_inter_blocks");
    }
    if names.contains("vp8_pixels") {
        names.insert("vp8_blocks");
        names.insert("vp8_filter");
        names.insert("vp8_tile");
        names.insert("vp8_inter");
        names.insert("vp8_compensate");
    }
    if names.contains("vp8_compensate") {
        names.insert("vp8_subpixel");
        names.insert("vp8_tile");
    }
    if names.contains("vp8_subpixel") {
        names.insert("vp8_predict");
    }
    if names.contains("vp8_inter_blocks") {
        names.insert("vp8_blocks");
        names.insert("vp8_inter_modes");
    }
    if names.contains("vp8_inter_modes") {
        names.insert("vp8_inter");
        names.insert("vp8_modes");
        names.insert("vp8_inter_vectors");
    }
    if names.contains("vp8_inter") {
        names.insert("vp8");
        names.insert("vp8_motion");
    }
    if names.contains("vp8_motion") {
        names.insert("vp8_tree");
    }
    if names.contains("vp8_filter") {
        names.insert("vp8_filter_edge");
    }
    if names.contains("vp8_filter_edge") {
        names.insert("vp8_predict");
    }
    if names.contains("vp8_tile") {
        names.insert("vp8_predict");
    }
    if names.contains("vp8_predict") {
        names.insert("vp8_inverse");
    }
    if names.contains("vp8_inverse") {
        names.insert("vp8_control");
    }
    if names.contains("vp8_blocks") {
        names.insert("vp8");
        names.insert("vp8_modes");
        names.insert("vp8_residual");
    }
    if names.contains("vp8_residual") {
        names.insert("vp8_token");
    }
    if names.contains("vp8_modes") {
        names.insert("vp8_control");
    }
    if names.contains("vp8_modes") || names.contains("vp8_token") {
        names.insert("vp8_tree");
    }
    if names.contains("vp8") {
        names.insert("byteorder");
        names.insert("vp8_bool");
        names.insert("vp8_control");
        names.insert("vp8_prob");
    }
    if names.contains("vp8_control") || names.contains("vp8_prob") || names.contains("vp8_tree") {
        names.insert("vp8_bool");
    }
    if names.contains("mjpeg") {
        names.insert("jpeg");
    }
    if names.contains("jpeg") {
        names.insert("jpeg_decode");
        names.insert("jpeg_entropy");
        names.insert("jpeg_progressive");
    }
    if names.contains("jpeg_progressive") {
        names.insert("jpeg_progressive_image");
    }
    if names.contains("jpeg_progressive_image") {
        names.insert("jpeg_decode");
        names.insert("jpeg_progressive_scan");
    }
    if names.contains("jpeg_progressive_scan") {
        names.insert("jpeg_progressive_bits");
    }
    if names.contains("jpeg_progressive_bits") {
        names.insert("jpeg_read_bits");
    }
    if names.contains("jpeg_decode") {
        names.insert("jpeg_headers");
        names.insert("jpeg_read_bits");
    }
    if names.contains("jpeg_entropy")
        || names.contains("jpeg_headers")
        || names.contains("jpeg_read_bits")
    {
        names.insert("jpeg_dct");
    }
    if names.contains("jpeg_dct") {
        names.insert("byteorder");
    }
    if names.contains("png") {
        names.insert("zlib");
    }
    if names.contains("webp") || names.contains("webp_alpha") {
        names.insert("webp_stream");
    }
    if names.contains("webp_stream") {
        names.insert("webp_entropy");
        names.insert("webp_filters");
    }
    if names.contains("webp_entropy") {
        names.insert("webp_prefix");
    }
    if names.contains("webp_prefix") {
        names.insert("deflate_huffman");
    }
    if names.contains("webp_entropy") || names.contains("webp_filters") || names.contains("webp_prefix") {
        names.insert("webp_math");
    }
    if names.contains("webp") || names.contains("webp_entropy") || names.contains("webp_prefix") {
        names.insert("byteorder");
    }
    if names.contains("av1_video_packets") {
        names.insert("av1_obu");
        names.insert("av1_video_pixels");
    }
    if names.contains("av1_video_pixels") {
        names.insert("av1_video_picture");
        names.insert("av1_segment_map");
        names.insert("av1_video_references");
        names.insert("av1_video_cdf");
        names.insert("av1_inter_frame_pixels");
    }
    if names.contains("av1_video_cdf") {
        names.insert("av1_block_delta");
        names.insert("av1_lf_delta");
        names.insert("av1_segment_symbols");
        names.insert("av1_lossless");
        names.insert("av1_inter_tile");
    }
    if names.contains("av1_video_references") {
        names.insert("av1_inter_tile");
        names.insert("av1_mv_estimate");
        names.insert("av1_segment_map");
        names.insert("byteorder");
    }
    if names.contains("av1_inter_frame_pixels") {
        names.insert("av1_inter_tile");
        names.insert("av1_frame_restoration");
        names.insert("av1_inter_segment");
        names.insert("av1_segment_map");
        names.insert("av1_segments");
    }
    if names.contains("av1_inter_tile") {
        names.insert("av1_block_delta");
        names.insert("av1_lf_grid");
        names.insert("av1_inter_block_header");
        names.insert("av1_inter_chroma_group");
        names.insert("av1_inter_frame");
        names.insert("av1_inter_intra");
        names.insert("av1_inter_pixels");
        names.insert("av1_inter_reconstruct");
        names.insert("av1_inter_segment");
        names.insert("av1_inter_tile_edges");
        names.insert("av1_inter_tile_filter");
        names.insert("av1_restoration_grid");
        names.insert("av1_tile_group");
        names.insert("av1_tile_walk");
    }
    if names.contains("av1_inter_segment") {
        names.insert("av1_entropy");
        names.insert("av1_inter_block_header");
        names.insert("av1_segment_features");
        names.insert("av1_segment_map");
        names.insert("av1_segment_symbols");
        names.insert("av1_segments");
    }
    if names.contains("av1_inter_tile_filter") {
        names.insert("av1_filter_grid");
        names.insert("av1_frame_filters");
        names.insert("av1_lf_grid");
    }
    if names.contains("av1_inter_chroma_group") {
        names.insert("av1_inter_pixels");
        names.insert("av1_mv_spatial");
    }
    if names.contains("av1_inter_intra") {
        names.insert("av1_color_block");
        names.insert("av1_inter_tile_edges");
        names.insert("av1_intra");
        names.insert("av1_transform");
    }
    if names.contains("av1_inter_tile_edges") {
        names.insert("av1_inter_tail");
        names.insert("av1_inter_tx");
    }
    if names.contains("av1_tile_walk") {
        names.insert("av1_partition_context");
        names.insert("av1_tiles");
        names.insert("byteorder");
    }
    if names.contains("avif_pixels") {
        names.insert("avif");
        names.insert("av1_lossless_mono");
    }
    if names.contains("av1_lossless_mono") {
        names.insert("av1_lossless");
    }
    if names.contains("av1_lossless") {
        names.insert("av1_segment_features");
        names.insert("av1_segment_map");
        names.insert("av1_block_delta");
        names.insert("av1_lf_grid");
        names.insert("av1_tile");
        names.insert("av1_color_block");
        names.insert("av1_frame_filters");
        names.insert("av1_partition_context");
        names.insert("av1_frame_restoration");
        names.insert("av1_superres");
        names.insert("av1_tile_raster");
    }
    if names.contains("av1_frame_restoration") {
        names.insert("av1_frame_filters");
        names.insert("av1_restoration_plane");
        names.insert("av1_superres");
    }
    if names.contains("av1_superres") {
        names.insert("av1_cdef_plane");
        names.insert("bytes");
    }
    if names.contains("av1_restoration_plane") {
        names.insert("av1_restoration_grid");
        names.insert("av1_sgr");
    }
    if names.contains("av1_restoration_grid") {
        names.insert("av1_filters");
        names.insert("av1_restoration_unit");
        names.insert("byteorder");
    }
    if names.contains("av1_restoration_unit") {
        names.insert("av1_subexp");
        names.insert("bytes");
    }
    if names.contains("av1_subexp") {
        names.insert("av1_entropy");
    }
    if names.contains("av1_sgr") {
        names.insert("av1_wiener");
    }
    if names.contains("av1_wiener") {
        names.insert("av1_intra_edges");
    }
    if names.contains("av1_frame_filters") {
        names.insert("av1_segment_map");
        names.insert("av1_segments");
        names.insert("av1_cdef_plane");
        names.insert("av1_deblock_plane");
        names.insert("av1_filter_grid");
        names.insert("av1_filters");
    }
    if names.contains("av1_cdef_plane") {
        names.insert("av1_cdef_filter");
        names.insert("av1_filters");
        names.insert("av1_tile_raster");
    }
    if names.contains("av1_deblock_plane") {
        names.insert("av1_segment_features");
        names.insert("av1_segment_map");
        names.insert("av1_lf_grid");
        names.insert("av1_transform");
        names.insert("av1_deblock_edge");
    }
    if names.contains("av1_cdef_filter") || names.contains("av1_deblock_edge") {
        names.insert("av1_intra_edges");
    }
    if names.contains("av1_filter_grid") {
        names.insert("av1_chroma_layout");
        names.insert("av1_tile_raster");
    }
    if names.contains("av1_color_block") {
        names.insert("av1_cfl");
        names.insert("av1_chroma_layout");
        names.insert("av1_coeff_stream");
        names.insert("av1_dequant");
        names.insert("av1_intra_predict");
        names.insert("av1_pixel_plane");
    }
    if names.contains("av1_inter_reconstruct") {
        names.insert("av1_coeff_stream");
        names.insert("av1_dequant");
        names.insert("av1_inter_chroma");
        names.insert("av1_inverse");
        names.insert("av1_pixel_plane");
        names.insert("av1_reconstruct");
    }
    if names.contains("av1_inter_chroma") {
        names.insert("av1_chroma_layout");
        names.insert("av1_inter_tx");
    }
    if names.contains("av1_chroma_layout") {
        names.insert("av1_transform");
    }
    if names.contains("av1_partition_context") {
        names.insert("av1_blocks");
    }
    if names.contains("av1_coeff_stream") {
        names.insert("av1_coeff_context");
        names.insert("av1_inter_type");
        names.insert("av1_levels");
        names.insert("av1_residual");
        names.insert("av1_transform");
    }
    if names.contains("av1_coeff_context") {
        names.insert("av1_coeff");
    }
    if names.contains("av1_pixel_plane") {
        names.insert("av1_reconstruct");
        names.insert("av1_intra_edges");
    }
    if names.contains("avif") {
        names.insert("avif_location");
        names.insert("avif_references");
        names.insert("av1_sequence");
    }
    if names.contains("avif") || names.contains("avif_references") {
        names.insert("avif_properties");
    }
    if names.contains("av1_tile") {
        names.insert("av1_blocks");
        names.insert("av1_dequant");
        names.insert("av1_intra");
        names.insert("av1_intra_predict");
        names.insert("av1_inverse");
        names.insert("av1_levels");
        names.insert("av1_picture");
        names.insert("av1_reconstruct");
        names.insert("av1_residual");
        names.insert("av1_tile_begin");
    }
    if names.contains("av1_tile_begin") {
        names.insert("av1_blocks");
        names.insert("av1_entropy");
        names.insert("av1_tile_group");
        names.insert("av1_tiles");
        names.insert("byteorder");
    }
    if names.contains("av1_inter_pixels") {
        names.insert("av1_compound_mask");
        names.insert("av1_inter_prediction");
        names.insert("av1_inter_tail");
        names.insert("av1_warp");
        names.insert("av1_wedge_mask");
    }
    if names.contains("av1_wedge_mask") {
        names.insert("av1_compound_mask");
    }
    if names.contains("av1_compound_mask") {
        names.insert("byteorder");
        names.insert("bytes");
    }
    if names.contains("av1_inter_tx") || names.contains("av1_inter_type") {
        names.insert("av1_transform");
        names.insert("bytes");
    }
    if names.contains("av1_inter_frame") {
        names.insert("av1_inter_tail");
        names.insert("av1_mv_projection");
        names.insert("av1_video_picture");
    }
    if names.contains("av1_inter_tail") {
        names.insert("av1_compound_prediction");
        names.insert("av1_inter_vectors");
        names.insert("av1_interintra");
        names.insert("av1_interp_filter");
        names.insert("av1_local_motion");
        names.insert("av1_motion_mode");
        names.insert("av1_transform");
    }
    if names.contains("av1_local_motion") {
        names.insert("av1_local_fit");
        names.insert("av1_mv_spatial");
    }
    if names.contains("av1_local_fit") {
        names.insert("av1_warp");
    }
    if names.contains("av1_warp") {
        names.insert("av1_warp_tables");
        names.insert("byteorder");
    }
    if names.contains("av1_compound_prediction") || names.contains("av1_interintra") {
        names.insert("av1_wedge_index");
    }
    if names.contains("av1_wedge_index")
        || names.contains("av1_interp_filter")
        || names.contains("av1_motion_mode")
    {
        names.insert("av1_entropy");
    }
    if names.contains("av1_inter_vectors") {
        names.insert("av1_inter_motion");
        names.insert("av1_mv_assign");
        names.insert("av1_mv_global");
        names.insert("av1_mv_spatial");
    }
    if names.contains("av1_mv_history") {
        names.insert("av1_mv_estimate");
        names.insert("av1_mv_global");
        names.insert("av1_mv_spatial");
    }
    if names.contains("av1_mv_spatial") {
        names.insert("av1_inter_mode");
        names.insert("av1_mv_extra");
        names.insert("av1_mv_grid");
        names.insert("av1_mv_temporal");
    }
    if names.contains("av1_mv_temporal") {
        names.insert("av1_mv_field");
        names.insert("av1_mv_neighbor");
    }
    if names.contains("av1_mv_estimate") {
        names.insert("av1_mv_field");
    }
    if names.contains("av1_mv_field") {
        names.insert("av1_mv_projection");
        names.insert("av1_mv_scan");
    }
    if names.contains("av1_mv_projection") {
        names.insert("av1_mv_candidates");
    }
    if names.contains("av1_mv_extra") {
        names.insert("av1_mv_grid");
    }
    if names.contains("av1_mv_grid") || names.contains("av1_mv_global") {
        names.insert("av1_mv_neighbor");
        names.insert("byteorder");
    }
    if names.contains("av1_mv_neighbor") {
        names.insert("av1_mv_candidates");
        names.insert("av1_mv");
        names.insert("av1_mv_scan");
        names.insert("av1_ref_choice");
    }
    if names.contains("av1_mv_assign") {
        names.insert("av1_inter_motion");
        names.insert("av1_mv_candidates");
    }
    if names.contains("av1_mv_candidates") {
        names.insert("byteorder");
        names.insert("bytes");
    }
    if names.contains("av1_inter_motion") {
        names.insert("av1_entropy");
        names.insert("av1_inter_mode");
        names.insert("av1_mv");
        names.insert("av1_ref_choice");
    }
    if names.contains("av1_inter_block_header")
        || names.contains("av1_inter_mode")
        || names.contains("av1_mv")
        || names.contains("av1_ref_choice")
    {
        names.insert("av1_entropy");
    }
    if names.contains("av1_picture") {
        names.insert("av1_frame");
        names.insert("av1_tile_group");
    }
    if names.contains("av1_frame") {
        names.insert("av1_frame_control");
        names.insert("av1_frame_size");
        names.insert("av1_filters");
        names.insert("av1_grain");
        names.insert("av1_quant");
        names.insert("av1_segments");
        names.insert("av1_sequence");
        names.insert("av1_tiles");
    }
    if names.contains("av1_video_picture") {
        names.insert("av1_tile_group");
        names.insert("av1_video_header");
        names.insert("av1_video_history");
    }
    if names.contains("av1_video_history") {
        names.insert("av1_video_tail");
    }
    if names.contains("av1_video_tail") {
        names.insert("av1_filters");
        names.insert("av1_frame_control");
        names.insert("av1_global_motion");
        names.insert("av1_grain");
        names.insert("av1_segments");
        names.insert("av1_skip_mode");
    }
    if names.contains("av1_global_motion") {
        names.insert("av1_header_subexp");
        names.insert("byteorder");
    }
    if names.contains("av1_header_subexp") || names.contains("av1_skip_mode") {
        names.insert("av1_bits");
    }
    if names.contains("av1_video_header") {
        names.insert("av1_frame_control");
        names.insert("av1_frame_size");
        names.insert("av1_quant");
        names.insert("av1_reference_order");
        names.insert("av1_reference_state");
        names.insert("av1_tiles");
    }
    if names.contains("av1_reference_state") {
        names.insert("av1_frame_size");
        names.insert("byteorder");
    }
    if names.contains("av1_reference_order") {
        names.insert("bytes");
    }
    if names.contains("av1_frame_control") {
        names.insert("av1_sequence");
        names.insert("byteorder");
    }
    if names.contains("av1_frame_size") {
        names.insert("av1_sequence");
    }
    if names.contains("av1_sequence") {
        names.insert("av1_obu");
        names.insert("av1_color");
        names.insert("bytes");
    }
    if names.contains("av1_color") {
        names.insert("av1_bits");
    }
    if names.contains("av1_filters") || names.contains("av1_grain") {
        names.insert("av1_bits");
        names.insert("bytes");
    }
    if names.contains("av1_blocks") {
        names.insert("av1_partition");
    }
    if names.contains("av1_intra") {
        names.insert("av1_segment_features");
        names.insert("av1_segment_symbols");
        names.insert("av1_block_delta");
        names.insert("av1_intra_tables");
        names.insert("av1_lf_delta");
    }
    if names.contains("av1_lf_grid") {
        names.insert("av1_lf_delta");
        names.insert("av1_tile_raster");
        names.insert("bytes");
    }
    if names.contains("av1_lf_delta") {
        names.insert("av1_block_delta");
    }
    if names.contains("av1_block_delta") {
        names.insert("av1_entropy");
    }
    if names.contains("av1_inter_prediction") {
        names.insert("av1_subpel_filters");
        names.insert("byteorder");
    }
    if names.contains("av1_intra_predict") {
        names.insert("av1_filter_intra");
        names.insert("av1_intra_edges");
        names.insert("av1_intra_predict_tables");
        names.insert("byteorder");
    }
    if names.contains("av1_filter_intra") {
        names.insert("av1_intra_edges");
        names.insert("av1_intra_predict_tables");
    }
    if names.contains("av1_cfl") {
        names.insert("av1_intra_edges");
    }
    if names.contains("av1_intra_edges") {
        names.insert("bytes");
    }
    if names.contains("av1_partition") {
        names.insert("av1_entropy");
    }
    if names.contains("av1_reconstruct") {
        names.insert("av1_inverse");
    }
    if names.contains("av1_inverse") {
        names.insert("av1_inverse_axis");
        names.insert("av1_transform");
    }
    if names.contains("av1_inverse_axis") {
        names.insert("av1_inverse_tables");
        names.insert("byteorder");
    }
    if names.contains("av1_dequant") {
        names.insert("av1_dequant_tables");
        names.insert("av1_quant");
        names.insert("av1_quant_matrix");
        names.insert("av1_scan");
    }
    if names.contains("av1_quant_matrix") {
        names.insert("av1_quant_matrix_tables");
        names.insert("av1_transform");
    }
    if names.contains("av1_levels") {
        names.insert("av1_coeff");
        names.insert("av1_levels_tables");
        names.insert("av1_scan");
    }
    if names.contains("av1_scan") {
        names.insert("av1_transform");
    }
    if names.contains("av1_residual") {
        names.insert("av1_coeff");
        names.insert("av1_residual_tables");
        names.insert("av1_transform");
    }
    if names.contains("av1_transform") || names.contains("av1_coeff") {
        names.insert("av1_entropy");
    }
    if names.contains("av1_coeff") {
        names.insert("av1_coeff_tables");
    }
    if names.contains("av1_segment_map") {
        names.insert("av1_segment_symbols");
        names.insert("av1_tile_raster");
        names.insert("bytes");
    }
    if names.contains("av1_segment_symbols") {
        names.insert("av1_entropy");
    }
    if names.contains("av1_segment_features") {
        names.insert("av1_segments");
    }
    if names.contains("av1_entropy") {
        names.insert("av1_bits");
        names.insert("byteorder");
        names.insert("bytes");
    }
    if names.contains("av1_quant") || names.contains("av1_segments") {
        names.insert("av1_bits");
    }
    if names.contains("av1_segments") {
        names.insert("bytes");
    }
    if names.contains("av1_tile_group") {
        names.insert("av1_obu");
        names.insert("av1_tiles");
        names.insert("byteorder");
    }
    if names.contains("av1_tiles") {
        names.insert("av1_bits");
        names.insert("bytes");
    }
    if names.contains("mp4") {
        names.insert("mp4_chunks");
        names.insert("mp4_fragments");
    }
    if names.contains("mp4_chunks") {
        names.insert("mp4_tables");
    }
    if names.contains("mp4_fragments") {
        names.insert("mp4_fragment_header");
        names.insert("mp4_fragment_runs");
    }
    if names.contains("avif_location")
        || names.contains("avif_properties")
        || names.contains("mp4_tables")
        || names.contains("mp4_fragment_header")
        || names.contains("mp4_fragment_runs")
    {
        names.insert("bmff");
    }
    if names.contains("jxl") {
        names.insert("bmff");
        names.insert("jxl_frame");
        names.insert("jxl_modular");
        names.insert("jxl_multigroup");
        names.insert("jxl_vardct");
        names.insert("jxl_toc");
    }
    if names.contains("jxl_multigroup") {
        names.insert("jxl_modular");
        names.insert("jxl_group_records");
        names.insert("jxl_toc");
    }
    if names.contains("jxl_vardct") {
        names.insert("jxl_vardct_pass");
        names.insert("jxl_vardct_canvas");
        names.insert("jxl_vardct_ac");
        names.insert("jxl_vardct_lf");
        names.insert("jxl_vardct_layout");
        names.insert("jxl_vardct_order");
        names.insert("jxl_vardct_sigma");
        names.insert("jxl_toc");
        names.insert("jxl_modular");
        names.insert("jxl_hybrid");
    }
    if names.contains("jxl_vardct_canvas") {
        names.insert("jxl_vardct_render");
        names.insert("jxl_epf");
        names.insert("jxl_gaborish");
        names.insert("jxl_group_join");
        names.insert("jxl_opsin");
        names.insert("jxl_modular");
        names.insert("jxl_layout");
    }
    if names.contains("jxl_vardct_render") {
        names.insert("jxl_vardct_lf");
        names.insert("jxl_afv");
        names.insert("jxl_vardct_order");
        names.insert("jxl_vardct_llf");
        names.insert("jxl_vardct_matrix");
        names.insert("jxl_vardct_smooth");
        names.insert("jxl_vardct_special");
        names.insert("jxl_hybrid");
    }
    if names.contains("jxl_vardct_ac") {
        names.insert("jxl_vardct_order");
        names.insert("jxl_permutation");
        names.insert("jxl_rank_inverse");
        names.insert("jxl_layout");
        names.insert("bytes");
    }
    if names.contains("jxl_rank_inverse") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_vardct_lf") {
        names.insert("jxl_bits");
        names.insert("jxl_hybrid");
        names.insert("jxl_samples");
    }
    if names.contains("jxl_vardct_layout") {
        names.insert("jxl_vardct_order");
        names.insert("bytes");
    }
    if names.contains("jxl_vardct_sigma") {
        names.insert("jxl_vardct_order");
        names.insert("jxl_dct");
    }
    if names.contains("jxl_vardct_order") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_vardct_pass") {
        names.insert("jxl_vardct_order");
        names.insert("jxl_samples");
        names.insert("jxl_hybrid");
    }
    if names.contains("jxl_vardct_matrix") {
        names.insert("jxl_afv_weights");
        names.insert("jxl_vardct_weight");
        names.insert("jxl_dct");
    }
    if names.contains("jxl_vardct_weight") {
        names.insert("jxl_fixed");
        names.insert("jxl_dct");
    }
    if names.contains("jxl_fixed") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_vardct_llf") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_vardct_smooth") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_vardct_special") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_gaborish") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_epf") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_afv") {
        names.insert("jxl_dct");
    }
    if names.contains("jxl_opsin") {
        names.insert("jxl_srgb");
        names.insert("jxl_dct");
        names.insert("bytes");
    }
    if names.contains("jxl_srgb") {
        names.insert("jxl_samples");
        names.insert("bytes");
    }
    if names.contains("jxl_dct") {
        names.insert("jxl_hybrid");
        names.insert("jxl_samples");
        names.insert("byteorder");
    }
    if names.contains("jxl_modular") {
        names.insert("jxl_group_layout");
        names.insert("jxl_transform");
        names.insert("jxl_raster");
    }
    if names.contains("jxl_transform") {
        names.insert("jxl_squeeze");
        names.insert("jxl_bits");
        names.insert("jxl_palette");
        names.insert("jxl_rct");
        names.insert("jxl_layout");
    }
    if names.contains("jxl_squeeze") {
        names.insert("jxl_bits");
        names.insert("jxl_layout");
    }
    if names.contains("jxl_palette") {
        names.insert("jxl_raster");
    }
    if names.contains("jxl_raster") {
        names.insert("jxl_layout");
        names.insert("jxl_ma");
        names.insert("jxl_rct");
        names.insert("jxl_weighted");
    }
    if names.contains("jxl_ma") {
        names.insert("jxl_entropy");
        names.insert("jxl_predict");
    }
    if names.contains("jxl_toc") {
        names.insert("jxl_permutation");
    }
    if names.contains("jxl_permutation") {
        names.insert("jxl_entropy");
        names.insert("jxl_lehmer");
    }
    if names.contains("jxl_lehmer") {
        names.insert("jxl_hybrid");
        names.insert("jxl_samples");
        names.insert("bytes");
    }
    if names.contains("jxl_entropy") {
        names.insert("jxl_lz77");
        names.insert("jxl_window");
        names.insert("jxl_alias");
        names.insert("jxl_histogram");
        names.insert("jxl_huffman");
        names.insert("byteorder");
    }
    if names.contains("jxl_huffman") {
        names.insert("jxl_prefix");
    }
    if names.contains("jxl_prefix") {
        names.insert("deflate_huffman");
        names.insert("jxl_hybrid");
        names.insert("jxl_samples");
    }
    if names.contains("jxl_huffman") || names.contains("jxl_weighted") {
        names.insert("jxl_hybrid");
        names.insert("bytes");
    }
    if names.contains("jxl_predict") || names.contains("jxl_rct") || names.contains("jxl_weighted") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_hybrid") || names.contains("jxl_rct") {
        names.insert("jxl_bits");
    }
    if names.contains("jxl_alias") || names.contains("jxl_histogram") {
        names.insert("jxl_bits");
        names.insert("jxl_hybrid");
        names.insert("jxl_samples");
        names.insert("bytes");
    }
    if names.contains("jxl_lz77") {
        names.insert("jxl_bits");
        names.insert("jxl_hybrid");
    }
    if names.contains("jxl_window") || names.contains("jxl_lz77") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_group_records") {
        names.insert("jxl_group_join");
        names.insert("jxl_layout");
    }
    if names.contains("jxl_group_join") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_group_layout") {
        names.insert("jxl_layout");
        names.insert("jxl_hybrid");
        names.insert("jxl_bits");
    }
    if names.contains("jxl_layout") {
        names.insert("jxl_samples");
    }
    if names.contains("jxl_samples") {
        names.insert("byteorder");
    }
    if names.contains("jxl_frame") {
        names.insert("jxl_metadata");
        names.insert("jxl_filter");
        names.insert("jxl_passes");
    }
    if names.contains("jxl_passes") {
        names.insert("jxl_bits");
        names.insert("bytes");
    }
    if names.contains("jxl_metadata") {
        names.insert("jxl_color");
        names.insert("jxl_size");
        names.insert("bytes");
    }
    if names.contains("jxl_color") || names.contains("jxl_filter") || names.contains("jxl_size") || names.contains("jxl_toc") {
        names.insert("jxl_bits");
    }
    if names.contains("jxl_toc") {
        names.insert("byteorder");
    }
    if names.contains("jxl_bits") {
        names.insert("zstd_bits");
    }
    if names.contains("bmff") {
        names.insert("byteorder");
    }
    if names.contains("zlib") {
        names.insert("byteorder");
    }
    if names.contains("gzip") || names.contains("zlib") {
        names.insert("checksum");
        names.insert("deflate");
        names.insert("deflate_write");
    }
    if names.contains("http") {
        names.insert("http_chunked");
        names.insert("http_head");
    }
    if names.contains("http_chunked") || names.contains("http_head") {
        names.insert("http_syntax");
    }
    if names.contains("deflate") {
        names.insert("deflate_dynamic");
        names.insert("deflate_symbol");
    }
    if names.contains("deflate_dynamic") || names.contains("deflate_symbol") {
        names.insert("deflate_huffman");
    }
    if names.contains("deflate_huffman") {
        names.insert("zstd_bits");
    }
    if names.contains("tls13_tcp") {
        names.insert("byteorder");
        names.insert("tcp_io");
        names.insert("tls13_session");
    }
    if names.contains("tls13_session") {
        names.insert("tls13_hello");
        names.insert("tls13_record");
        names.insert("tls13_server_flight");
    }
    if names.contains("tls13_server_flight") {
        names.insert("byteorder");
        names.insert("tls13_auth");
        names.insert("tls13_handshake");
        names.insert("tls13_traffic");
    }
    if names.contains("tls13_traffic") {
        names.insert("tls13_kdf");
    }
    if names.contains("tls13_auth") {
        names.insert("byteorder");
        names.insert("x509_rsa");
    }
    if names.contains("x509_rsa") {
        names.insert("x509");
        names.insert("rsa");
    }
    if names.contains("rsa") {
        names.insert("big");
        names.insert("sha256");
    }
    if names.contains("tls13_hello") {
        names.insert("tls13_extensions");
        names.insert("tls13_handshake");
        names.insert("tls13_kex");
    }
    if names.contains("tls13_kex") {
        names.insert("tls13_kdf");
        names.insert("x25519");
    }
    if names.contains("tls13_kdf") {
        names.insert("hkdf_sha256");
    }
    if names.contains("hkdf_sha256") {
        names.insert("hmac_sha256");
    }
    if names.contains("hmac_sha256") {
        names.insert("sha256");
    }
    if names.contains("sha256") {
        names.insert("word32");
    }
    if names.contains("tls13_record") {
        names.insert("chacha20_poly1305");
    }
    if names.contains("chacha20_poly1305") {
        names.insert("chacha20");
        names.insert("poly1305");
    }
    if names.contains("chacha20") || names.contains("poly1305") {
        names.insert("byteorder");
        names.insert("word32");
    }
    if names.contains("x25519") {
        names.insert("byteorder");
    }
    if names.contains("tls13_extensions") {
        names.insert("byteorder");
    }
    if names.contains("dns_udp") {
        names.insert("dns_tcp");
    }
    if names.contains("dns_tcp") {
        names.insert("dns");
        names.insert("tcp_io");
    }
    if names.contains("dns_cache") {
        names.insert("dns");
    }
    if names.contains("dns") {
        names.insert("byteorder");
    }
    if names.contains("byteorder") {
        names.insert("bytes");
    }
    if names.contains("base64")
        || names.contains("deflate_huffman")
        || names.contains("deflate_write")
        || names.contains("http")
        || names.contains("jpeg")
        || names.contains("sha256")
        || names.contains("tls13_handshake")
        || names.contains("time")
        || names.contains("utf8")
        || names.contains("webp_math")
        || names.contains("zstd")
    {
        names.insert("bytes");
    }
    if names.contains("zstd") {
        names.insert("xxhash");
        names.insert("zstd_blocks");
    }
    if names.contains("deflate_write") || names.contains("zstd") {
        names.insert("lz77");
    }
    if names.contains("zstd_blocks") {
        names.insert("zstd_exec");
        names.insert("zstd_huffman");
        names.insert("zstd_sequences");
    }
    if names.contains("zstd_huffman") || names.contains("zstd_sequences") {
        names.insert("zstd_fse");
    }
    if names.contains("zstd_fse") {
        names.insert("bytes");
        names.insert("zstd_bits");
    }
    if names.contains("winpath") {
        names.insert("path");
    }
    if names.contains("path") {
        names.insert("strings");
    }
    if names.contains("x509") {
        names.insert("der");
    }
    if names.contains("big") {
        names.insert("math");
    }
    if names.contains("fs") {
        names.insert("io");
    }
    let mut io_effects = Vec::new();
    if names.contains("dns_udp") {
        io_effects.push("Udp");
    }
    if names.contains("tcp_io") {
        io_effects.extend(["Entropy", "Tcp"]);
    }
    if names.contains("io") || names.contains("log_io") || names.contains("trace_io") {
        io_effects.push("FileSystem");
    }
    if names.contains("atomic") || names.contains("channel") {
        io_effects.push("Storage");
    }
    let modules = names
        .into_iter()
        .map(|name| match name {
            "atomic" => Ok(include_bytes!("../../stdlib/atomic.amber").as_slice()),
            "avi" => Ok(include_bytes!("../../stdlib/avi.amber").as_slice()),
            "avi_data" => Ok(include_bytes!("../../stdlib/avi_data.amber").as_slice()),
            "avi_headers" => Ok(include_bytes!("../../stdlib/avi_headers.amber").as_slice()),
            "avi_writer" => Ok(include_bytes!("../../stdlib/avi_writer.amber").as_slice()),
            "ivf" => Ok(include_bytes!("../../stdlib/ivf.amber").as_slice()),
            "video_nal" => Ok(include_bytes!("../../stdlib/video_nal.amber").as_slice()),
            "av1_bits" => Ok(include_bytes!("../../stdlib/av1_bits.amber").as_slice()),
            "av1_cdef_filter" => Ok(include_bytes!("../../stdlib/av1_cdef_filter.amber").as_slice()),
            "av1_cdef_plane" => Ok(include_bytes!("../../stdlib/av1_cdef_plane.amber").as_slice()),
            "av1_cfl" => Ok(include_bytes!("../../stdlib/av1_cfl.amber").as_slice()),
            "av1_block_delta" => Ok(include_bytes!("../../stdlib/av1_block_delta.amber").as_slice()),
            "av1_blocks" => Ok(include_bytes!("../../stdlib/av1_blocks.amber").as_slice()),
            "av1_chroma_layout" => Ok(include_bytes!("../../stdlib/av1_chroma_layout.amber").as_slice()),
            "av1_coeff" => Ok(include_bytes!("../../stdlib/av1_coeff.amber").as_slice()),
            "av1_coeff_context" => Ok(include_bytes!("../../stdlib/av1_coeff_context.amber").as_slice()),
            "av1_coeff_stream" => Ok(include_bytes!("../../stdlib/av1_coeff_stream.amber").as_slice()),
            "av1_coeff_tables" => Ok(include_bytes!("../../stdlib/av1_coeff_tables.amber").as_slice()),
            "av1_color" => Ok(include_bytes!("../../stdlib/av1_color.amber").as_slice()),
            "av1_color_block" => Ok(include_bytes!("../../stdlib/av1_color_block.amber").as_slice()),
            "av1_compound_mask" => Ok(include_bytes!("../../stdlib/av1_compound_mask.amber").as_slice()),
            "av1_compound_prediction" => Ok(include_bytes!("../../stdlib/av1_compound_prediction.amber").as_slice()),
            "av1_deblock_edge" => Ok(include_bytes!("../../stdlib/av1_deblock_edge.amber").as_slice()),
            "av1_deblock_plane" => Ok(include_bytes!("../../stdlib/av1_deblock_plane.amber").as_slice()),
            "av1_dequant" => Ok(include_bytes!("../../stdlib/av1_dequant.amber").as_slice()),
            "av1_dequant_tables" => Ok(include_bytes!("../../stdlib/av1_dequant_tables.amber").as_slice()),
            "av1_entropy" => Ok(include_bytes!("../../stdlib/av1_entropy.amber").as_slice()),
            "av1_filter_grid" => Ok(include_bytes!("../../stdlib/av1_filter_grid.amber").as_slice()),
            "av1_filter_intra" => Ok(include_bytes!("../../stdlib/av1_filter_intra.amber").as_slice()),
            "av1_filters" => Ok(include_bytes!("../../stdlib/av1_filters.amber").as_slice()),
            "av1_frame" => Ok(include_bytes!("../../stdlib/av1_frame.amber").as_slice()),
            "av1_frame_control" => Ok(include_bytes!("../../stdlib/av1_frame_control.amber").as_slice()),
            "av1_frame_filters" => Ok(include_bytes!("../../stdlib/av1_frame_filters.amber").as_slice()),
            "av1_frame_restoration" => {
                Ok(include_bytes!("../../stdlib/av1_frame_restoration.amber").as_slice())
            }
            "av1_frame_size" => Ok(include_bytes!("../../stdlib/av1_frame_size.amber").as_slice()),
            "av1_global_motion" => Ok(include_bytes!("../../stdlib/av1_global_motion.amber").as_slice()),
            "av1_grain" => Ok(include_bytes!("../../stdlib/av1_grain.amber").as_slice()),
            "av1_header_subexp" => Ok(include_bytes!("../../stdlib/av1_header_subexp.amber").as_slice()),
            "av1_inter_prediction" => Ok(include_bytes!("../../stdlib/av1_inter_prediction.amber").as_slice()),
            "av1_inter_block_header" => Ok(include_bytes!("../../stdlib/av1_inter_block_header.amber").as_slice()),
            "av1_inter_chroma" => Ok(include_bytes!("../../stdlib/av1_inter_chroma.amber").as_slice()),
            "av1_inter_chroma_group" => {
                Ok(include_bytes!("../../stdlib/av1_inter_chroma_group.amber").as_slice())
            }
            "av1_inter_frame" => Ok(include_bytes!("../../stdlib/av1_inter_frame.amber").as_slice()),
            "av1_inter_frame_pixels" => {
                Ok(include_bytes!("../../stdlib/av1_inter_frame_pixels.amber").as_slice())
            }
            "av1_inter_intra" => Ok(include_bytes!("../../stdlib/av1_inter_intra.amber").as_slice()),
            "av1_inter_mode" => Ok(include_bytes!("../../stdlib/av1_inter_mode.amber").as_slice()),
            "av1_inter_motion" => Ok(include_bytes!("../../stdlib/av1_inter_motion.amber").as_slice()),
            "av1_inter_pixels" => Ok(include_bytes!("../../stdlib/av1_inter_pixels.amber").as_slice()),
            "av1_inter_reconstruct" => Ok(include_bytes!("../../stdlib/av1_inter_reconstruct.amber").as_slice()),
            "av1_inter_segment" => Ok(include_bytes!("../../stdlib/av1_inter_segment.amber").as_slice()),
            "av1_inter_tail" => Ok(include_bytes!("../../stdlib/av1_inter_tail.amber").as_slice()),
            "av1_inter_tile" => Ok(include_bytes!("../../stdlib/av1_inter_tile.amber").as_slice()),
            "av1_inter_tile_edges" => Ok(include_bytes!("../../stdlib/av1_inter_tile_edges.amber").as_slice()),
            "av1_inter_tile_filter" => Ok(include_bytes!("../../stdlib/av1_inter_tile_filter.amber").as_slice()),
            "av1_inter_tx" => Ok(include_bytes!("../../stdlib/av1_inter_tx.amber").as_slice()),
            "av1_inter_type" => Ok(include_bytes!("../../stdlib/av1_inter_type.amber").as_slice()),
            "av1_inter_vectors" => Ok(include_bytes!("../../stdlib/av1_inter_vectors.amber").as_slice()),
            "av1_interintra" => Ok(include_bytes!("../../stdlib/av1_interintra.amber").as_slice()),
            "av1_interp_filter" => Ok(include_bytes!("../../stdlib/av1_interp_filter.amber").as_slice()),
            "av1_intra" => Ok(include_bytes!("../../stdlib/av1_intra.amber").as_slice()),
            "av1_intra_edges" => Ok(include_bytes!("../../stdlib/av1_intra_edges.amber").as_slice()),
            "av1_intra_predict" => Ok(include_bytes!("../../stdlib/av1_intra_predict.amber").as_slice()),
            "av1_intra_predict_tables" => Ok(include_bytes!("../../stdlib/av1_intra_predict_tables.amber").as_slice()),
            "av1_intra_tables" => Ok(include_bytes!("../../stdlib/av1_intra_tables.amber").as_slice()),
            "av1_inverse" => Ok(include_bytes!("../../stdlib/av1_inverse.amber").as_slice()),
            "av1_inverse_axis" => Ok(include_bytes!("../../stdlib/av1_inverse_axis.amber").as_slice()),
            "av1_inverse_tables" => Ok(include_bytes!("../../stdlib/av1_inverse_tables.amber").as_slice()),
            "av1_levels" => Ok(include_bytes!("../../stdlib/av1_levels.amber").as_slice()),
            "av1_local_fit" => Ok(include_bytes!("../../stdlib/av1_local_fit.amber").as_slice()),
            "av1_local_motion" => Ok(include_bytes!("../../stdlib/av1_local_motion.amber").as_slice()),
            "av1_levels_tables" => Ok(include_bytes!("../../stdlib/av1_levels_tables.amber").as_slice()),
            "av1_lf_delta" => Ok(include_bytes!("../../stdlib/av1_lf_delta.amber").as_slice()),
            "av1_lf_grid" => Ok(include_bytes!("../../stdlib/av1_lf_grid.amber").as_slice()),
            "av1_lossless" => Ok(include_bytes!("../../stdlib/av1_lossless.amber").as_slice()),
            "av1_lossless_mono" => Ok(include_bytes!("../../stdlib/av1_lossless_mono.amber").as_slice()),
            "av1_obu" => Ok(include_bytes!("../../stdlib/av1_obu.amber").as_slice()),
            "av1_partition" => Ok(include_bytes!("../../stdlib/av1_partition.amber").as_slice()),
            "av1_partition_context" => Ok(include_bytes!("../../stdlib/av1_partition_context.amber").as_slice()),
            "av1_picture" => Ok(include_bytes!("../../stdlib/av1_picture.amber").as_slice()),
            "av1_pixel_plane" => Ok(include_bytes!("../../stdlib/av1_pixel_plane.amber").as_slice()),
            "av1_quant" => Ok(include_bytes!("../../stdlib/av1_quant.amber").as_slice()),
            "av1_quant_matrix" => Ok(include_bytes!("../../stdlib/av1_quant_matrix.amber").as_slice()),
            "av1_quant_matrix_tables" => Ok(include_bytes!("../../stdlib/av1_quant_matrix_tables.amber").as_slice()),
            "av1_reconstruct" => Ok(include_bytes!("../../stdlib/av1_reconstruct.amber").as_slice()),
            "av1_reference_order" => Ok(include_bytes!("../../stdlib/av1_reference_order.amber").as_slice()),
            "av1_reference_state" => Ok(include_bytes!("../../stdlib/av1_reference_state.amber").as_slice()),
            "av1_residual" => Ok(include_bytes!("../../stdlib/av1_residual.amber").as_slice()),
            "av1_residual_tables" => Ok(include_bytes!("../../stdlib/av1_residual_tables.amber").as_slice()),
            "av1_restoration_grid" => Ok(include_bytes!("../../stdlib/av1_restoration_grid.amber").as_slice()),
            "av1_restoration_plane" => Ok(include_bytes!("../../stdlib/av1_restoration_plane.amber").as_slice()),
            "av1_restoration_unit" => Ok(include_bytes!("../../stdlib/av1_restoration_unit.amber").as_slice()),
            "av1_scan" => Ok(include_bytes!("../../stdlib/av1_scan.amber").as_slice()),
            "av1_segment_features" => Ok(include_bytes!("../../stdlib/av1_segment_features.amber").as_slice()),
            "av1_segment_map" => Ok(include_bytes!("../../stdlib/av1_segment_map.amber").as_slice()),
            "av1_segment_symbols" => Ok(include_bytes!("../../stdlib/av1_segment_symbols.amber").as_slice()),
            "av1_segments" => Ok(include_bytes!("../../stdlib/av1_segments.amber").as_slice()),
            "av1_sgr" => Ok(include_bytes!("../../stdlib/av1_sgr.amber").as_slice()),
            "av1_skip_mode" => Ok(include_bytes!("../../stdlib/av1_skip_mode.amber").as_slice()),
            "av1_subexp" => Ok(include_bytes!("../../stdlib/av1_subexp.amber").as_slice()),
            "av1_sequence" => Ok(include_bytes!("../../stdlib/av1_sequence.amber").as_slice()),
            "av1_superres" => Ok(include_bytes!("../../stdlib/av1_superres.amber").as_slice()),
            "av1_subpel_filters" => Ok(include_bytes!("../../stdlib/av1_subpel_filters.amber").as_slice()),
            "av1_mv" => Ok(include_bytes!("../../stdlib/av1_mv.amber").as_slice()),
            "av1_motion_mode" => Ok(include_bytes!("../../stdlib/av1_motion_mode.amber").as_slice()),
            "av1_mv_assign" => Ok(include_bytes!("../../stdlib/av1_mv_assign.amber").as_slice()),
            "av1_mv_candidates" => Ok(include_bytes!("../../stdlib/av1_mv_candidates.amber").as_slice()),
            "av1_mv_estimate" => Ok(include_bytes!("../../stdlib/av1_mv_estimate.amber").as_slice()),
            "av1_mv_extra" => Ok(include_bytes!("../../stdlib/av1_mv_extra.amber").as_slice()),
            "av1_mv_field" => Ok(include_bytes!("../../stdlib/av1_mv_field.amber").as_slice()),
            "av1_mv_global" => Ok(include_bytes!("../../stdlib/av1_mv_global.amber").as_slice()),
            "av1_mv_grid" => Ok(include_bytes!("../../stdlib/av1_mv_grid.amber").as_slice()),
            "av1_mv_history" => Ok(include_bytes!("../../stdlib/av1_mv_history.amber").as_slice()),
            "av1_mv_neighbor" => Ok(include_bytes!("../../stdlib/av1_mv_neighbor.amber").as_slice()),
            "av1_mv_projection" => Ok(include_bytes!("../../stdlib/av1_mv_projection.amber").as_slice()),
            "av1_mv_scan" => Ok(include_bytes!("../../stdlib/av1_mv_scan.amber").as_slice()),
            "av1_mv_spatial" => Ok(include_bytes!("../../stdlib/av1_mv_spatial.amber").as_slice()),
            "av1_mv_temporal" => Ok(include_bytes!("../../stdlib/av1_mv_temporal.amber").as_slice()),
            "av1_ref_choice" => Ok(include_bytes!("../../stdlib/av1_ref_choice.amber").as_slice()),
            "av1_tile" => Ok(include_bytes!("../../stdlib/av1_tile.amber").as_slice()),
            "av1_tile_begin" => Ok(include_bytes!("../../stdlib/av1_tile_begin.amber").as_slice()),
            "av1_tile_group" => Ok(include_bytes!("../../stdlib/av1_tile_group.amber").as_slice()),
            "av1_tile_walk" => Ok(include_bytes!("../../stdlib/av1_tile_walk.amber").as_slice()),
            "av1_tile_raster" => Ok(include_bytes!("../../stdlib/av1_tile_raster.amber").as_slice()),
            "av1_tiles" => Ok(include_bytes!("../../stdlib/av1_tiles.amber").as_slice()),
            "av1_transform" => Ok(include_bytes!("../../stdlib/av1_transform.amber").as_slice()),
            "av1_video_header" => Ok(include_bytes!("../../stdlib/av1_video_header.amber").as_slice()),
            "av1_video_history" => Ok(include_bytes!("../../stdlib/av1_video_history.amber").as_slice()),
            "av1_video_picture" => Ok(include_bytes!("../../stdlib/av1_video_picture.amber").as_slice()),
            "av1_containers" => Ok(include_bytes!("../../stdlib/av1_containers.amber").as_slice()),
            "av1_video_packets" => Ok(include_bytes!("../../stdlib/av1_video_packets.amber").as_slice()),
            "av1_video_pixels" => {
                Ok(include_bytes!("../../stdlib/av1_video_pixels.amber").as_slice())
            }
            "av1_video_cdf" => Ok(include_bytes!("../../stdlib/av1_video_cdf.amber").as_slice()),
            "av1_video_references" => {
                Ok(include_bytes!("../../stdlib/av1_video_references.amber").as_slice())
            }
            "av1_video_tail" => Ok(include_bytes!("../../stdlib/av1_video_tail.amber").as_slice()),
            "av1_warp" => Ok(include_bytes!("../../stdlib/av1_warp.amber").as_slice()),
            "av1_warp_tables" => Ok(include_bytes!("../../stdlib/av1_warp_tables.amber").as_slice()),
            "av1_wiener" => Ok(include_bytes!("../../stdlib/av1_wiener.amber").as_slice()),
            "av1_wedge_index" => Ok(include_bytes!("../../stdlib/av1_wedge_index.amber").as_slice()),
            "av1_wedge_mask" => Ok(include_bytes!("../../stdlib/av1_wedge_mask.amber").as_slice()),
            "avif" => Ok(include_bytes!("../../stdlib/avif.amber").as_slice()),
            "avif_location" => Ok(include_bytes!("../../stdlib/avif_location.amber").as_slice()),
            "avif_pixels" => Ok(include_bytes!("../../stdlib/avif_pixels.amber").as_slice()),
            "avif_properties" => Ok(include_bytes!("../../stdlib/avif_properties.amber").as_slice()),
            "avif_references" => Ok(include_bytes!("../../stdlib/avif_references.amber").as_slice()),
            "base64" => Ok(include_bytes!("../../stdlib/base64.amber").as_slice()),
            "big" => Ok(include_bytes!("../../stdlib/big.amber").as_slice()),
            "bmff" => Ok(include_bytes!("../../stdlib/bmff.amber").as_slice()),
            "byteorder" => Ok(include_bytes!("../../stdlib/byteorder.amber").as_slice()),
            "bytes" => Ok(include_bytes!("../../stdlib/bytes.amber").as_slice()),
            "cbor" => Ok(include_bytes!("../../stdlib/cbor.amber").as_slice()),
            "chacha20" => Ok(include_bytes!("../../stdlib/chacha20.amber").as_slice()),
            "chacha20_poly1305" => {
                Ok(include_bytes!("../../stdlib/chacha20_poly1305.amber").as_slice())
            }
            "channel" => Ok(include_bytes!("../../stdlib/channel.amber").as_slice()),
            "checksum" => Ok(include_bytes!("../../stdlib/checksum.amber").as_slice()),
            "collections" => Ok(include_bytes!("../../stdlib/collections.amber").as_slice()),
            "decimal" => Ok(include_bytes!("../../stdlib/decimal.amber").as_slice()),
            "deflate" => Ok(include_bytes!("../../stdlib/deflate.amber").as_slice()),
            "deflate_dynamic" => Ok(include_bytes!("../../stdlib/deflate_dynamic.amber").as_slice()),
            "deflate_huffman" => Ok(include_bytes!("../../stdlib/deflate_huffman.amber").as_slice()),
            "deflate_symbol" => Ok(include_bytes!("../../stdlib/deflate_symbol.amber").as_slice()),
            "deflate_write" => Ok(include_bytes!("../../stdlib/deflate_write.amber").as_slice()),
            "der" => Ok(include_bytes!("../../stdlib/der.amber").as_slice()),
            "dns" => Ok(include_bytes!("../../stdlib/dns.amber").as_slice()),
            "dns_cache" => Ok(include_bytes!("../../stdlib/dns_cache.amber").as_slice()),
            "dns_tcp" => Ok(include_bytes!("../../stdlib/dns_tcp.amber").as_slice()),
            "dns_udp" => Ok(include_bytes!("../../stdlib/dns_udp.amber").as_slice()),
            "fs" => Ok(include_bytes!("../../stdlib/fs.amber").as_slice()),
            "gzip" => Ok(include_bytes!("../../stdlib/gzip.amber").as_slice()),
            "jpeg" => Ok(include_bytes!("../../stdlib/jpeg.amber").as_slice()),
            "jpeg_dct" => Ok(include_bytes!("../../stdlib/jpeg_dct.amber").as_slice()),
            "jpeg_decode" => Ok(include_bytes!("../../stdlib/jpeg_decode.amber").as_slice()),
            "jpeg_entropy" => Ok(include_bytes!("../../stdlib/jpeg_entropy.amber").as_slice()),
            "jpeg_headers" => Ok(include_bytes!("../../stdlib/jpeg_headers.amber").as_slice()),
            "jpeg_progressive" => Ok(include_bytes!("../../stdlib/jpeg_progressive.amber").as_slice()),
            "jpeg_progressive_bits" => {
                Ok(include_bytes!("../../stdlib/jpeg_progressive_bits.amber").as_slice())
            }
            "jpeg_progressive_image" => {
                Ok(include_bytes!("../../stdlib/jpeg_progressive_image.amber").as_slice())
            }
            "jpeg_progressive_scan" => {
                Ok(include_bytes!("../../stdlib/jpeg_progressive_scan.amber").as_slice())
            }
            "jpeg_read_bits" => Ok(include_bytes!("../../stdlib/jpeg_read_bits.amber").as_slice()),
            "jxl" => Ok(include_bytes!("../../stdlib/jxl.amber").as_slice()),
            "jxl_alias" => Ok(include_bytes!("../../stdlib/jxl_alias.amber").as_slice()),
            "jxl_bits" => Ok(include_bytes!("../../stdlib/jxl_bits.amber").as_slice()),
            "jxl_color" => Ok(include_bytes!("../../stdlib/jxl_color.amber").as_slice()),
            "jxl_entropy" => Ok(include_bytes!("../../stdlib/jxl_entropy.amber").as_slice()),
            "jxl_filter" => Ok(include_bytes!("../../stdlib/jxl_filter.amber").as_slice()),
            "jxl_frame" => Ok(include_bytes!("../../stdlib/jxl_frame.amber").as_slice()),
            "jxl_group_join" => Ok(include_bytes!("../../stdlib/jxl_group_join.amber").as_slice()),
            "jxl_group_layout" => Ok(include_bytes!("../../stdlib/jxl_group_layout.amber").as_slice()),
            "jxl_group_records" => Ok(include_bytes!("../../stdlib/jxl_group_records.amber").as_slice()),
            "jxl_histogram" => Ok(include_bytes!("../../stdlib/jxl_histogram.amber").as_slice()),
            "jxl_huffman" => Ok(include_bytes!("../../stdlib/jxl_huffman.amber").as_slice()),
            "jxl_hybrid" => Ok(include_bytes!("../../stdlib/jxl_hybrid.amber").as_slice()),
            "jxl_layout" => Ok(include_bytes!("../../stdlib/jxl_layout.amber").as_slice()),
            "jxl_lehmer" => Ok(include_bytes!("../../stdlib/jxl_lehmer.amber").as_slice()),
            "jxl_lz77" => Ok(include_bytes!("../../stdlib/jxl_lz77.amber").as_slice()),
            "jxl_ma" => Ok(include_bytes!("../../stdlib/jxl_ma.amber").as_slice()),
            "jxl_metadata" => Ok(include_bytes!("../../stdlib/jxl_metadata.amber").as_slice()),
            "jxl_modular" => Ok(include_bytes!("../../stdlib/jxl_modular.amber").as_slice()),
            "jxl_multigroup" => Ok(include_bytes!("../../stdlib/jxl_multigroup.amber").as_slice()),
            "jxl_palette" => Ok(include_bytes!("../../stdlib/jxl_palette.amber").as_slice()),
            "jxl_passes" => Ok(include_bytes!("../../stdlib/jxl_passes.amber").as_slice()),
            "jxl_permutation" => Ok(include_bytes!("../../stdlib/jxl_permutation.amber").as_slice()),
            "jxl_rank_inverse" => Ok(include_bytes!("../../stdlib/jxl_rank_inverse.amber").as_slice()),
            "jxl_predict" => Ok(include_bytes!("../../stdlib/jxl_predict.amber").as_slice()),
            "jxl_prefix" => Ok(include_bytes!("../../stdlib/jxl_prefix.amber").as_slice()),
            "jxl_raster" => Ok(include_bytes!("../../stdlib/jxl_raster.amber").as_slice()),
            "jxl_rct" => Ok(include_bytes!("../../stdlib/jxl_rct.amber").as_slice()),
            "jxl_samples" => Ok(include_bytes!("../../stdlib/jxl_samples.amber").as_slice()),
            "jxl_size" => Ok(include_bytes!("../../stdlib/jxl_size.amber").as_slice()),
            "jxl_squeeze" => Ok(include_bytes!("../../stdlib/jxl_squeeze.amber").as_slice()),
            "jxl_toc" => Ok(include_bytes!("../../stdlib/jxl_toc.amber").as_slice()),
            "jxl_transform" => Ok(include_bytes!("../../stdlib/jxl_transform.amber").as_slice()),
            "jxl_dct" => Ok(include_bytes!("../../stdlib/jxl_dct.amber").as_slice()),
            "jxl_afv" => Ok(include_bytes!("../../stdlib/jxl_afv.amber").as_slice()),
            "jxl_afv_weights" => Ok(include_bytes!("../../stdlib/jxl_afv_weights.amber").as_slice()),
            "jxl_epf" => Ok(include_bytes!("../../stdlib/jxl_epf.amber").as_slice()),
            "jxl_fixed" => Ok(include_bytes!("../../stdlib/jxl_fixed.amber").as_slice()),
            "jxl_gaborish" => Ok(include_bytes!("../../stdlib/jxl_gaborish.amber").as_slice()),
            "jxl_opsin" => Ok(include_bytes!("../../stdlib/jxl_opsin.amber").as_slice()),
            "jxl_srgb" => Ok(include_bytes!("../../stdlib/jxl_srgb.amber").as_slice()),
            "jxl_vardct" => Ok(include_bytes!("../../stdlib/jxl_vardct.amber").as_slice()),
            "jxl_vardct_ac" => Ok(include_bytes!("../../stdlib/jxl_vardct_ac.amber").as_slice()),
            "jxl_vardct_canvas" => Ok(include_bytes!("../../stdlib/jxl_vardct_canvas.amber").as_slice()),
            "jxl_vardct_layout" => Ok(include_bytes!("../../stdlib/jxl_vardct_layout.amber").as_slice()),
            "jxl_vardct_lf" => Ok(include_bytes!("../../stdlib/jxl_vardct_lf.amber").as_slice()),
            "jxl_vardct_llf" => Ok(include_bytes!("../../stdlib/jxl_vardct_llf.amber").as_slice()),
            "jxl_vardct_matrix" => Ok(include_bytes!("../../stdlib/jxl_vardct_matrix.amber").as_slice()),
            "jxl_vardct_order" => Ok(include_bytes!("../../stdlib/jxl_vardct_order.amber").as_slice()),
            "jxl_vardct_pass" => Ok(include_bytes!("../../stdlib/jxl_vardct_pass.amber").as_slice()),
            "jxl_vardct_render" => Ok(include_bytes!("../../stdlib/jxl_vardct_render.amber").as_slice()),
            "jxl_vardct_sigma" => Ok(include_bytes!("../../stdlib/jxl_vardct_sigma.amber").as_slice()),
            "jxl_vardct_smooth" => Ok(include_bytes!("../../stdlib/jxl_vardct_smooth.amber").as_slice()),
            "jxl_vardct_special" => Ok(include_bytes!("../../stdlib/jxl_vardct_special.amber").as_slice()),
            "jxl_vardct_weight" => Ok(include_bytes!("../../stdlib/jxl_vardct_weight.amber").as_slice()),
            "jxl_weighted" => Ok(include_bytes!("../../stdlib/jxl_weighted.amber").as_slice()),
            "jxl_window" => Ok(include_bytes!("../../stdlib/jxl_window.amber").as_slice()),
            "hkdf_sha256" => Ok(include_bytes!("../../stdlib/hkdf_sha256.amber").as_slice()),
            "hmac_sha256" => Ok(include_bytes!("../../stdlib/hmac_sha256.amber").as_slice()),
            "http" => Ok(include_bytes!("../../stdlib/http.amber").as_slice()),
            "http_chunked" => Ok(include_bytes!("../../stdlib/http_chunked.amber").as_slice()),
            "http_head" => Ok(include_bytes!("../../stdlib/http_head.amber").as_slice()),
            "http_syntax" => Ok(include_bytes!("../../stdlib/http_syntax.amber").as_slice()),
            "io" => Ok(include_bytes!("../../stdlib/io.amber").as_slice()),
            "iter" => Ok(include_bytes!("../../stdlib/iter.amber").as_slice()),
            "json" => Ok(include_bytes!("../../stdlib/json.amber").as_slice()),
            "json_write" => Ok(include_bytes!("../../stdlib/json_write.amber").as_slice()),
            "log" => Ok(include_bytes!("../../stdlib/log.amber").as_slice()),
            "log_io" => Ok(include_bytes!("../../stdlib/log_io.amber").as_slice()),
            "lz77" => Ok(include_bytes!("../../stdlib/lz77.amber").as_slice()),
            "math" => Ok(include_bytes!("../../stdlib/math.amber").as_slice()),
            "metrics" => Ok(include_bytes!("../../stdlib/metrics.amber").as_slice()),
            "mjpeg" => Ok(include_bytes!("../../stdlib/mjpeg.amber").as_slice()),
            "mjpeg_containers" => Ok(include_bytes!("../../stdlib/mjpeg_containers.amber").as_slice()),
            "mp4" => Ok(include_bytes!("../../stdlib/mp4.amber").as_slice()),
            "mp4_chunks" => Ok(include_bytes!("../../stdlib/mp4_chunks.amber").as_slice()),
            "mp4_fragment_header" => {
                Ok(include_bytes!("../../stdlib/mp4_fragment_header.amber").as_slice())
            }
            "mp4_fragment_runs" => {
                Ok(include_bytes!("../../stdlib/mp4_fragment_runs.amber").as_slice())
            }
            "mp4_fragments" => Ok(include_bytes!("../../stdlib/mp4_fragments.amber").as_slice()),
            "mp4_tables" => Ok(include_bytes!("../../stdlib/mp4_tables.amber").as_slice()),
            "path" => Ok(include_bytes!("../../stdlib/path.amber").as_slice()),
            "png" => Ok(include_bytes!("../../stdlib/png.amber").as_slice()),
            "poly1305" => Ok(include_bytes!("../../stdlib/poly1305.amber").as_slice()),
            "random" => Ok(include_bytes!("../../stdlib/random.amber").as_slice()),
            "riff" => Ok(include_bytes!("../../stdlib/riff.amber").as_slice()),
            "rsa" => Ok(include_bytes!("../../stdlib/rsa.amber").as_slice()),
            "sha256" => Ok(include_bytes!("../../stdlib/sha256.amber").as_slice()),
            "sort" => Ok(include_bytes!("../../stdlib/sort.amber").as_slice()),
            "strings" => Ok(include_bytes!("../../stdlib/strings.amber").as_slice()),
            "sync" => Ok(include_bytes!("../../stdlib/sync.amber").as_slice()),
            "task" => Ok(include_bytes!("../../stdlib/task.amber").as_slice()),
            "tcp_io" => Ok(include_bytes!("../../stdlib/tcp_io.amber").as_slice()),
            "time" => Ok(include_bytes!("../../stdlib/time.amber").as_slice()),
            "tls13_auth" => Ok(include_bytes!("../../stdlib/tls13_auth.amber").as_slice()),
            "tls13_extensions" => {
                Ok(include_bytes!("../../stdlib/tls13_extensions.amber").as_slice())
            }
            "tls13_handshake" => Ok(include_bytes!("../../stdlib/tls13_handshake.amber").as_slice()),
            "tls13_hello" => Ok(include_bytes!("../../stdlib/tls13_hello.amber").as_slice()),
            "tls13_kdf" => Ok(include_bytes!("../../stdlib/tls13_kdf.amber").as_slice()),
            "tls13_kex" => Ok(include_bytes!("../../stdlib/tls13_kex.amber").as_slice()),
            "tls13_record" => Ok(include_bytes!("../../stdlib/tls13_record.amber").as_slice()),
            "tls13_server_flight" => {
                Ok(include_bytes!("../../stdlib/tls13_server_flight.amber").as_slice())
            }
            "tls13_session" => Ok(include_bytes!("../../stdlib/tls13_session.amber").as_slice()),
            "tls13_tcp" => Ok(include_bytes!("../../stdlib/tls13_tcp.amber").as_slice()),
            "tls13_traffic" => Ok(include_bytes!("../../stdlib/tls13_traffic.amber").as_slice()),
            "trace" => Ok(include_bytes!("../../stdlib/trace.amber").as_slice()),
            "trace_io" => Ok(include_bytes!("../../stdlib/trace_io.amber").as_slice()),
            "utf8" => Ok(include_bytes!("../../stdlib/utf8.amber").as_slice()),
            "vp8" => Ok(include_bytes!("../../stdlib/vp8.amber").as_slice()),
            "vp8_blocks" => Ok(include_bytes!("../../stdlib/vp8_blocks.amber").as_slice()),
            "vp8_bool" => Ok(include_bytes!("../../stdlib/vp8_bool.amber").as_slice()),
            "vp8_compensate" => Ok(include_bytes!("../../stdlib/vp8_compensate.amber").as_slice()),
            "vp8_control" => Ok(include_bytes!("../../stdlib/vp8_control.amber").as_slice()),
            "vp8_filter" => Ok(include_bytes!("../../stdlib/vp8_filter.amber").as_slice()),
            "vp8_filter_edge" => Ok(include_bytes!("../../stdlib/vp8_filter_edge.amber").as_slice()),
            "vp8_inter" => Ok(include_bytes!("../../stdlib/vp8_inter.amber").as_slice()),
            "vp8_inter_blocks" => Ok(include_bytes!("../../stdlib/vp8_inter_blocks.amber").as_slice()),
            "vp8_inter_modes" => Ok(include_bytes!("../../stdlib/vp8_inter_modes.amber").as_slice()),
            "vp8_inter_vectors" => Ok(include_bytes!("../../stdlib/vp8_inter_vectors.amber").as_slice()),
            "vp8_inverse" => Ok(include_bytes!("../../stdlib/vp8_inverse.amber").as_slice()),
            "vp8_modes" => Ok(include_bytes!("../../stdlib/vp8_modes.amber").as_slice()),
            "vp8_motion" => Ok(include_bytes!("../../stdlib/vp8_motion.amber").as_slice()),
            "vp8_pixels" => Ok(include_bytes!("../../stdlib/vp8_pixels.amber").as_slice()),
            "vp8_predict" => Ok(include_bytes!("../../stdlib/vp8_predict.amber").as_slice()),
            "vp8_prob" => Ok(include_bytes!("../../stdlib/vp8_prob.amber").as_slice()),
            "vp8_residual" => Ok(include_bytes!("../../stdlib/vp8_residual.amber").as_slice()),
            "vp8_subpixel" => Ok(include_bytes!("../../stdlib/vp8_subpixel.amber").as_slice()),
            "vp8_tile" => Ok(include_bytes!("../../stdlib/vp8_tile.amber").as_slice()),
            "vp8_token" => Ok(include_bytes!("../../stdlib/vp8_token.amber").as_slice()),
            "vp8_tree" => Ok(include_bytes!("../../stdlib/vp8_tree.amber").as_slice()),
            "vp8_containers" => Ok(include_bytes!("../../stdlib/vp8_containers.amber").as_slice()),
            "vp8_video" => Ok(include_bytes!("../../stdlib/vp8_video.amber").as_slice()),
            "vp9_entropy" => Ok(include_bytes!("../../stdlib/vp9_entropy.amber").as_slice()),
            "vp9_frame" => Ok(include_bytes!("../../stdlib/vp9_frame.amber").as_slice()),
            "vp9_header" => Ok(include_bytes!("../../stdlib/vp9_header.amber").as_slice()),
            "vp9_packet" => Ok(include_bytes!("../../stdlib/vp9_packet.amber").as_slice()),
            "ebml" => Ok(include_bytes!("../../stdlib/ebml.amber").as_slice()),
            "webm" => Ok(include_bytes!("../../stdlib/webm.amber").as_slice()),
            "webm_track" => Ok(include_bytes!("../../stdlib/webm_track.amber").as_slice()),
            "webp" => Ok(include_bytes!("../../stdlib/webp.amber").as_slice()),
            "webp_alpha" => Ok(include_bytes!("../../stdlib/webp_alpha.amber").as_slice()),
            "webp_animation" => Ok(include_bytes!("../../stdlib/webp_animation.amber").as_slice()),
            "webp_canvas" => Ok(include_bytes!("../../stdlib/webp_canvas.amber").as_slice()),
            "webp_color" => Ok(include_bytes!("../../stdlib/webp_color.amber").as_slice()),
            "webp_entropy" => Ok(include_bytes!("../../stdlib/webp_entropy.amber").as_slice()),
            "webp_filters" => Ok(include_bytes!("../../stdlib/webp_filters.amber").as_slice()),
            "webp_math" => Ok(include_bytes!("../../stdlib/webp_math.amber").as_slice()),
            "webp_prefix" => Ok(include_bytes!("../../stdlib/webp_prefix.amber").as_slice()),
            "webp_stream" => Ok(include_bytes!("../../stdlib/webp_stream.amber").as_slice()),
            "webp_vp8" => Ok(include_bytes!("../../stdlib/webp_vp8.amber").as_slice()),
            "winpath" => Ok(include_bytes!("../../stdlib/winpath.amber").as_slice()),
            "word32" => Ok(include_bytes!("../../stdlib/word32.amber").as_slice()),
            "x25519" => Ok(include_bytes!("../../stdlib/x25519.amber").as_slice()),
            "x509" => Ok(include_bytes!("../../stdlib/x509.amber").as_slice()),
            "x509_rsa" => Ok(include_bytes!("../../stdlib/x509_rsa.amber").as_slice()),
            "xxhash" => Ok(include_bytes!("../../stdlib/xxhash.amber").as_slice()),
            "zlib" => Ok(include_bytes!("../../stdlib/zlib.amber").as_slice()),
            "zstd" => Ok(include_bytes!("../../stdlib/zstd.amber").as_slice()),
            "zstd_bits" => Ok(include_bytes!("../../stdlib/zstd_bits.amber").as_slice()),
            "zstd_blocks" => Ok(include_bytes!("../../stdlib/zstd_blocks.amber").as_slice()),
            "zstd_exec" => Ok(include_bytes!("../../stdlib/zstd_exec.amber").as_slice()),
            "zstd_fse" => Ok(include_bytes!("../../stdlib/zstd_fse.amber").as_slice()),
            "zstd_huffman" => Ok(include_bytes!("../../stdlib/zstd_huffman.amber").as_slice()),
            "zstd_sequences" => Ok(include_bytes!("../../stdlib/zstd_sequences.amber").as_slice()),
            _ => Err(format!("E_POLICY: unknown standard module {name}")),
        })
        .collect::<Answer<Vec<_>>>()?;
    if !modules.is_empty() {
        let layer = policy
            .layers
            .entry("stdlib".to_owned())
            .or_insert_with(|| Layer {
                depends_on: Vec::new(),
                effects: Vec::new(),
            });
        if !layer.depends_on.is_empty() || !layer.effects.is_empty() {
            return Err("E_POLICY: the standard library layer must be pure and independent".into());
        }
    }
    if !io_effects.is_empty() {
        let layer = policy
            .layers
            .entry("stdlib_io".to_owned())
            .or_insert_with(|| Layer {
                depends_on: vec!["stdlib".to_owned()],
                effects: io_effects.iter().map(|name| (*name).to_owned()).collect(),
            });
        if layer.depends_on != ["stdlib"]
            || layer.effects.len() != io_effects.len()
            || !io_effects
                .iter()
                .all(|&name| layer.effects.iter().any(|effect| effect == name))
        {
            return Err(format!(
                "E_POLICY: stdlib_io depends on stdlib and allows {}",
                io_effects.join(" and ")
            ));
        }
    }
    Ok(modules)
}

pub fn is_test(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_test.amber"))
}

pub fn test_owner(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix("_sim_test.amber")
        .or_else(|| name.strip_suffix("_test.amber"))?;
    Some(path.with_file_name(format!("{stem}.amber")))
}

fn append_tests(
    source: &mut Vec<u8>,
    owner: &Path,
    virtual_files: &[PathBuf],
    read: &impl Fn(&Path) -> Answer<Vec<u8>>,
    on_file: &mut impl FnMut(&Path, Range<usize>, usize),
) -> Answer<()> {
    let stem = owner
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("expected a UTF-8 Amber filename")?;
    let stem = stem.strip_suffix(".amber").unwrap_or(stem);
    for suffix in ["_test.amber", "_sim_test.amber"] {
        let path = owner.with_file_name(format!("{stem}{suffix}"));
        if test_owner(&path).as_deref() != Some(owner) {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(info) if info.is_file() => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && virtual_files.contains(&path) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(_) => {
                return Err(format!(
                    "E_TEST_FILE: {} must be a regular file",
                    path.display()
                ));
            }
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
        source.extend([b'\n', 28]);
        append_file(source, &path, read, on_file)?;
        source.push(b'\n');
    }
    Ok(())
}

fn append_file(
    source: &mut Vec<u8>,
    path: &Path,
    read: &impl Fn(&Path) -> Answer<Vec<u8>>,
    on_file: &mut impl FnMut(&Path, Range<usize>, usize),
) -> Answer<()> {
    let raw = read(path)?;
    let checked = checked_source(&raw)?;
    let start = source.len();
    source.extend(checked);
    on_file(path, start..source.len(), raw.len() - checked.len());
    Ok(())
}

fn policy_header(policy: &Policy) -> Answer<String> {
    if policy.layers.is_empty() {
        return Err("project policy has no layers".into());
    }
    let mut output = String::new();
    for (name, layer) in &policy.layers {
        if !identifier(name) {
            return Err(format!("invalid layer name {name}"));
        }
        let dependencies =
            policy_items(&layer.depends_on, |value| policy.layers.contains_key(value))?;
        let effects = policy_items(&layer.effects, |value| {
            matches!(
                value,
                "Clock"
                    | "Random"
                    | "Entropy"
                    | "Schedule"
                    | "Storage"
                    | "Network"
                    | "Process"
                    | "Foreign"
                    | "FileSystem"
                    | "Tcp"
                    | "Udp"
            )
        })?;
        output.push_str(&format!("{name}\t{dependencies}\t{effects}\n"));
    }
    for (external, implementation) in &policy.extern_go {
        let valid = |name: &str| {
            name.split_once('.')
                .is_some_and(|(module, function)| identifier(module) && identifier(function))
        };
        if !valid(external) || !valid(implementation) {
            return Err(format!(
                "E_POLICY: extern_go requires qualified functions, found {external} and {implementation}"
            ));
        }
        output.push_str(&format!("@extern_go\t{external}\t{implementation}\n"));
    }
    for (name, hash) in &policy.packages {
        output.push_str(&format!("@package\t{name}\t{hash}\n"));
    }
    Ok(output)
}

fn policy_items(items: &[String], valid: impl Fn(&str) -> bool) -> Answer<String> {
    let mut ordered = BTreeSet::new();
    for item in items {
        if !valid(item) || !ordered.insert(item.as_str()) {
            return Err(format!("invalid or repeated project policy value {item}"));
        }
    }
    Ok(ordered.into_iter().flat_map(|item| [item, " "]).collect())
}

pub fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn qualified_name(value: &str) -> bool {
    let mut parts = value.split('.');
    parts.next().is_some_and(identifier)
        && parts.next().is_none_or(identifier)
        && parts.next().is_none()
}
