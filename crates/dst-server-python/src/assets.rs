//! Python bindings for cross-platform DST asset extraction, lookup, rendering, and conversion.

use std::{path::PathBuf, sync::Arc};

use dst_server::assets::{
    self, AlphaMode, AnimRenderOptions, AtlasPackOptions, AudioEncoding, AudioFormat, BitmapFormat,
    BuildArchive, Canvas, CatalogKind, ExtractOptions, ExtractScriptsOptions, Facing, Frame,
    FsbBank, KtexDecodeOptions, KtexEncodeOptions, ListFilter, PixelFormat, RenderFormat,
    RenderOptions, RenderVariant, SubsoundRef,
};
use pyo3::{
    prelude::*,
    pybacked::PyBackedBytes,
    types::{PyMapping, PyString},
};
use pyo3_async_runtimes::tokio::future_into_py;
use serde::Serialize;

use crate::{
    PyJson, anyhow_error, bounded_int, deserialize_py, optional_uint, parse_enum,
    spawn_blocking as blocking,
};

fn asset_json(data: assets::Result<impl Serialize>) -> anyhow::Result<PyJson> {
    Ok(PyJson(serde_json::to_value(data?)?))
}

fn parse_backdrop(value: Option<&Bound<'_, PyAny>>) -> PyResult<Option<[u8; 3]>> {
    value.map(deserialize_py::<[u8; 3]>).transpose()
}

fn decode_options(
    mipmap: Option<&Bound<'_, PyAny>>,
    alpha: &str,
    backdrop: Option<&Bound<'_, PyAny>>,
    flip_y: bool,
) -> PyResult<KtexDecodeOptions> {
    Ok(KtexDecodeOptions {
        mipmap: optional_uint(mipmap, usize::MAX as u64, "mipmap")?.unwrap_or(0),
        alpha: AlphaMode::parse(alpha, parse_backdrop(backdrop)?).map_err(anyhow_error)?,
        flip_y,
    })
}

fn encode_options(
    format: &str,
    generate_mipmaps: bool,
    premultiply_alpha: bool,
    flip_y: bool,
) -> PyResult<KtexEncodeOptions> {
    Ok(KtexEncodeOptions {
        format: parse_enum::<PixelFormat>(format)?,
        generate_mipmaps,
        premultiply_alpha,
        flip_y,
    })
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct PoCatalog(assets::PoCatalog);

#[pymethods]
impl PoCatalog {
    #[staticmethod]
    fn parse(py: Python<'_>, source: String) -> PyResult<Self> {
        let cat = py
            .detach(move || assets::PoCatalog::parse(&source))
            .map_err(anyhow_error)?;
        Ok(Self(cat))
    }

    fn __len__(&self) -> usize {
        self.0.len()
    }

    fn get(&self, msgctxt: &str) -> PyResult<PyJson> {
        PyJson::serialize(self.0.get(msgctxt))
    }

    fn translate(&self, msgctxt: &str) -> Option<&str> {
        self.0.translate(msgctxt)
    }

    #[pyo3(signature = (query="", *, prefix=None, limit=None))]
    fn search(
        &self,
        py: Python<'_>,
        query: &str,
        prefix: Option<&str>,
        limit: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyJson> {
        let limit = optional_uint(limit, usize::MAX as u64, "limit")?.unwrap_or(50);
        let hits = py.detach(|| self.0.search(query, prefix, limit));
        PyJson::serialize(hits)
    }
}

#[pyclass(module = "dst_server._native", frozen)]
pub(super) struct AssetStore(Arc<assets::AssetStore>);

impl AssetStore {
    // Serialize borrowed catalog data on the worker while the store is still alive.
    fn run<'py, T>(
        &self,
        py: Python<'py>,
        work: impl FnOnce(&assets::AssetStore) -> anyhow::Result<T> + Send + 'static,
    ) -> PyResult<Bound<'py, PyAny>>
    where
        T: for<'a> IntoPyObject<'a> + Send + 'static,
    {
        let store = self.0.clone();
        future_into_py(py, blocking(move || work(&store)))
    }
}

#[pymethods]
impl AssetStore {
    #[staticmethod]
    fn open(py: Python<'_>, source: PathBuf) -> PyResult<Bound<'_, PyAny>> {
        future_into_py(py, async move {
            let store = blocking(move || Ok(assets::AssetStore::open(&source)?)).await?;
            Ok(Self(Arc::new(store)))
        })
    }

    #[getter]
    fn info(&self) -> PyResult<PyJson> {
        PyJson::serialize(self.0.info())
    }

    #[getter]
    fn build_version(&self) -> Option<&str> {
        self.0.build_version()
    }

    fn is_stale(&self, py: Python<'_>) -> bool {
        let store = self.0.clone();
        py.detach(move || store.is_stale())
    }

    fn contains(&self, path: &str) -> bool {
        self.0.contains(path)
    }

    fn entry(&self, path: &str) -> PyResult<PyJson> {
        PyJson::serialize(self.0.entry(path))
    }

    #[pyo3(signature = (*, prefix=None, glob=None, extension=None, limit=None))]
    fn list(
        &self,
        prefix: Option<String>,
        glob: Option<String>,
        extension: Option<String>,
        limit: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyJson> {
        let limit = optional_uint(limit, usize::MAX as u64, "limit")?;
        PyJson::serialize(self.0.list(&ListFilter {
            prefix,
            glob,
            extension,
            limit,
        }))
    }

    fn read<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, move |store| Ok(store.read(&path)?))
    }

    fn read_text<'py>(&self, py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, move |store| Ok(store.read_text(&path)?))
    }

    #[pyo3(signature = (destination, *, prefix=None, glob=None, extension=None, limit=None, overwrite=false, convert_tex=false, slice_atlases=false, format="png"))]
    #[allow(clippy::too_many_arguments)]
    fn extract<'py>(
        &self,
        py: Python<'py>,
        destination: PathBuf,
        prefix: Option<String>,
        glob: Option<String>,
        extension: Option<String>,
        limit: Option<&Bound<'_, PyAny>>,
        overwrite: bool,
        convert_tex: bool,
        slice_atlases: bool,
        format: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let limit = optional_uint(limit, usize::MAX as u64, "limit")?;
        let opts = ExtractOptions {
            filter: ListFilter {
                prefix,
                glob,
                extension,
                limit,
            },
            overwrite,
            convert_tex,
            slice_atlases,
            format: parse_enum::<BitmapFormat>(format)?,
        };
        self.run(py, move |store| {
            asset_json(store.extract(&destination, &opts))
        })
    }

    fn find_atlas_element<'py>(
        &self,
        py: Python<'py>,
        element: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, move |store| {
            asset_json(store.find_atlas_element(&element))
        })
    }

    #[pyo3(signature = (locale="chinese_s"))]
    fn read_po<'py>(&self, py: Python<'py>, locale: &str) -> PyResult<Bound<'py, PyAny>> {
        let locale = locale.to_owned();
        self.run(py, move |store| Ok(PoCatalog(store.read_po(&locale)?)))
    }

    fn read_scrapbook<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_scrapbook()))
    }

    fn read_characters<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, move |store| Ok(store.read_characters()?.to_vec()))
    }

    fn read_loading_screens<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_loading_screens()))
    }

    fn read_recipes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_recipes()))
    }

    fn read_tech_tree<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_tech_tree()))
    }

    fn read_loot_tables<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_loot_tables()))
    }

    fn read_skins<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.read_skins()))
    }

    fn catalog<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |store| asset_json(store.catalog()))
    }

    #[pyo3(signature = (query, *, kind=None, limit=None))]
    fn search<'py>(
        &self,
        py: Python<'py>,
        query: String,
        kind: Option<&str>,
        limit: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kind = kind.map(parse_enum::<CatalogKind>).transpose()?;
        let limit = optional_uint(limit, usize::MAX as u64, "limit")?.unwrap_or(20);
        self.run(py, move |store| {
            asset_json(store.search(&query, kind, limit))
        })
    }

    #[pyo3(signature = (key, *, variant="auto", state=None, clip=None, frame=Frame::default(), canvas=Canvas::default(), format="png", backdrop=None))]
    #[allow(clippy::too_many_arguments)]
    fn render<'py>(
        &self,
        py: Python<'py>,
        key: String,
        variant: &str,
        state: Option<String>,
        clip: Option<String>,
        #[pyo3(from_py_with = deserialize_py)] frame: Frame,
        #[pyo3(from_py_with = deserialize_py)] canvas: Canvas,
        format: &str,
        backdrop: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let opts = RenderOptions {
            variant: parse_enum::<RenderVariant>(variant)?,
            state,
            clip,
            frame,
            canvas,
            format: parse_enum::<RenderFormat>(format)?,
            backdrop: parse_backdrop(backdrop)?,
        };
        self.run(py, move |store| Ok(store.render_with(&key, &opts)?))
    }

    fn inspect_audio<'py>(&self, py: Python<'py>, bank: String) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, move |store| asset_json(store.inspect_audio(&bank)))
    }

    #[pyo3(signature = (bank, subsound, *, format="wav", bitrate=None))]
    fn transcode_audio<'py>(
        &self,
        py: Python<'py>,
        bank: String,
        subsound: &Bound<'_, PyAny>,
        format: &str,
        bitrate: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let subsound = parse_subsound(subsound)?;
        let encoding = audio_encoding(format, bitrate)?;
        self.run(py, move |store| {
            Ok(store.open_fsb(&bank)?.transcode(subsound, encoding)?)
        })
    }

    #[pyo3(signature = (bank, destination, *, format="wav", bitrate=None, overwrite=false))]
    fn extract_audio<'py>(
        &self,
        py: Python<'py>,
        bank: String,
        destination: PathBuf,
        format: &str,
        bitrate: Option<&Bound<'_, PyAny>>,
        overwrite: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let encoding = audio_encoding(format, bitrate)?;
        self.run(py, move |store| {
            asset_json(
                store
                    .open_fsb(&bank)?
                    .extract_to(destination, encoding, overwrite),
            )
        })
    }
}

fn parse_subsound(value: &Bound<'_, PyAny>) -> PyResult<SubsoundRef<'static>> {
    if let Ok(text) = value.cast::<PyString>() {
        return Ok(SubsoundRef::Name(text.to_str()?.to_owned().into()));
    }
    let idx: usize = bounded_int(
        value,
        0,
        usize::MAX as u64,
        "subsound must be a non-negative integer index or name string",
    )?;
    Ok(SubsoundRef::Index(idx))
}

fn audio_encoding(format: &str, bitrate: Option<&Bound<'_, PyAny>>) -> PyResult<AudioEncoding> {
    AudioEncoding::new(
        parse_enum::<AudioFormat>(format)?,
        optional_uint(bitrate, u32::MAX.into(), "bitrate")?,
    )
    .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn inspect_ktex(data: PyBackedBytes) -> PyResult<PyJson> {
    let header = assets::inspect_ktex(&data).map_err(anyhow_error)?;
    PyJson::serialize(header)
}

#[pyfunction]
#[pyo3(signature = (data, *, format="png", mipmap=None, alpha="unpremultiply", backdrop=None, flip_y=true))]
pub(super) fn ktex_to_bitmap<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
    format: &str,
    mipmap: Option<&Bound<'_, PyAny>>,
    alpha: &str,
    backdrop: Option<&Bound<'_, PyAny>>,
    flip_y: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let opts = decode_options(mipmap, alpha, backdrop, flip_y)?;
    let format = parse_enum::<BitmapFormat>(format)?;
    future_into_py(
        py,
        blocking(move || Ok(assets::ktex_to_bitmap(&data, &opts, format)?)),
    )
}

#[pyfunction]
#[pyo3(signature = (data, *, format="dxt5", generate_mipmaps=true, premultiply_alpha=true, flip_y=true))]
pub(super) fn bitmap_to_ktex<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
    format: &str,
    generate_mipmaps: bool,
    premultiply_alpha: bool,
    flip_y: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let opts = encode_options(format, generate_mipmaps, premultiply_alpha, flip_y)?;
    future_into_py(
        py,
        blocking(move || Ok(assets::bitmap_to_ktex(&data, &opts)?)),
    )
}

#[pyfunction]
pub(super) fn parse_atlas(xml: &str) -> PyResult<PyJson> {
    let atlas = assets::parse_atlas(xml).map_err(anyhow_error)?;
    PyJson::serialize(atlas)
}

fn check_atlas_elements(count: usize) -> PyResult<()> {
    if count > AtlasPackOptions::MAX_ELEMENTS {
        return Err(anyhow_error(assets::Error::LimitExceeded {
            resource: "atlas elements",
            limit: AtlasPackOptions::MAX_ELEMENTS as u64,
            actual: count as u64,
        }));
    }
    Ok(())
}

#[pyfunction]
pub(super) fn render_atlas_xml(atlas: &Bound<'_, PyAny>) -> PyResult<String> {
    // Atlas, texture and elements, then each element and its six fields including variant.
    let limit = 3 + 7 * AtlasPackOptions::MAX_ELEMENTS;
    let value = crate::read_json_fields(atlas, 0, &mut 0, limit, crate::JsonInput::Plain)?;
    let atlas: assets::Atlas = serde_json::from_value(value)
        .map_err(|error| crate::invalid_argument(error.to_string()))?;
    check_atlas_elements(atlas.elements.len())?;
    assets::render_atlas_xml(&atlas).map_err(anyhow_error)
}

#[pyfunction]
#[pyo3(signature = (xml, tex_bytes, *, element=None, format="png", mipmap=None, alpha="unpremultiply", backdrop=None, flip_y=true))]
#[allow(clippy::too_many_arguments)]
pub(super) fn slice_atlas<'py>(
    py: Python<'py>,
    xml: String,
    tex_bytes: PyBackedBytes,
    element: Option<String>,
    format: &str,
    mipmap: Option<&Bound<'_, PyAny>>,
    alpha: &str,
    backdrop: Option<&Bound<'_, PyAny>>,
    flip_y: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let opts = decode_options(mipmap, alpha, backdrop, flip_y)?;
    let format = parse_enum::<BitmapFormat>(format)?;
    if let Some(el) = element {
        future_into_py(
            py,
            blocking(move || {
                let atlas = assets::parse_atlas(&xml)?;
                let decoded = assets::decode_atlas_texture(&tex_bytes, &opts)?;
                Ok(assets::slice_atlas_element(&atlas, &decoded, &el, format)?)
            }),
        )
    } else {
        future_into_py(
            py,
            blocking(move || {
                let atlas = assets::parse_atlas(&xml)?;
                let decoded = assets::decode_atlas_texture(&tex_bytes, &opts)?;
                Ok(assets::slice_atlas_all(&atlas, &decoded, format)?)
            }),
        )
    }
}

#[pyfunction]
#[pyo3(signature = (inputs, texture_name, *, max_size=None, padding=None, half_texel_inset=true, format="dxt5", generate_mipmaps=true, premultiply_alpha=true, flip_y=true))]
#[allow(clippy::too_many_arguments)]
pub(super) fn pack_atlas<'py>(
    py: Python<'py>,
    inputs: &Bound<'py, PyAny>,
    texture_name: String,
    max_size: Option<&Bound<'_, PyAny>>,
    padding: Option<&Bound<'_, PyAny>>,
    half_texel_inset: bool,
    format: &str,
    generate_mipmaps: bool,
    premultiply_alpha: bool,
    flip_y: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let defaults = AtlasPackOptions::default();
    let max_size =
        optional_uint(max_size, u32::MAX.into(), "max_size")?.unwrap_or(defaults.max_size);
    let padding = optional_uint(padding, u32::MAX.into(), "padding")?.unwrap_or(defaults.padding);
    let ktex = encode_options(format, generate_mipmaps, premultiply_alpha, flip_y)?;
    let mapping = inputs.cast::<PyMapping>()?;
    let count = mapping.len()?;
    check_atlas_elements(count)?;
    let mut pairs: Vec<(String, Vec<u8>)> = Vec::with_capacity(count);
    let mut total_bytes = 0usize;
    for key in mapping.try_iter()? {
        let key = key?;
        let name: String = key.extract()?;
        let val = mapping.get_item(&key)?;
        let bytes: PyBackedBytes = val.extract()?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > AtlasPackOptions::MAX_INPUT_BYTES {
            return Err(anyhow_error(assets::Error::LimitExceeded {
                resource: "pack_atlas input bytes",
                limit: AtlasPackOptions::MAX_INPUT_BYTES as u64,
                actual: total_bytes as u64,
            }));
        }
        pairs.push((name, bytes.as_ref().to_vec()));
    }
    let opts = AtlasPackOptions {
        max_size,
        padding,
        half_texel_inset,
        ktex,
    };
    future_into_py(py, async move {
        let packed =
            blocking(move || Ok(assets::pack_atlas(&pairs, &texture_name, &opts)?)).await?;
        let meta = PyJson(serde_json::json!({
            "atlas": packed.atlas,
            "width": packed.width,
            "height": packed.height,
        }));
        Ok((packed.xml, packed.image_bytes, meta))
    })
}

#[pyfunction]
#[pyo3(signature = (build_zip, *, anim_zip=None))]
pub(super) fn inspect_anim<'py>(
    py: Python<'py>,
    build_zip: PyBackedBytes,
    anim_zip: Option<PyBackedBytes>,
) -> PyResult<Bound<'py, PyAny>> {
    future_into_py(
        py,
        blocking(move || asset_json(assets::inspect_anim(&build_zip, anim_zip.as_deref()))),
    )
}

#[pyfunction]
#[pyo3(signature = (build_zip, *, anim_zip=None, textures=None, clip=None, bank=None, frame=Frame::default(), facing="down", scale=1.0, padding=16, canvas=Canvas::default(), format="png", backdrop=None, hide_layers=None, hide_symbols=None))]
#[allow(clippy::too_many_arguments)]
pub(super) fn render_anim<'py>(
    py: Python<'py>,
    build_zip: PyBackedBytes,
    anim_zip: Option<PyBackedBytes>,
    textures: Option<PyBackedBytes>,
    clip: Option<String>,
    bank: Option<String>,
    #[pyo3(from_py_with = deserialize_py)] frame: Frame,
    facing: &str,
    #[pyo3(from_py_with = deserialize_py)] scale: f32,
    #[pyo3(from_py_with = deserialize_py)] padding: u32,
    #[pyo3(from_py_with = deserialize_py)] canvas: Canvas,
    format: &str,
    backdrop: Option<&Bound<'_, PyAny>>,
    hide_layers: Option<Vec<String>>,
    hide_symbols: Option<Vec<String>>,
) -> PyResult<Bound<'py, PyAny>> {
    let opts = AnimRenderOptions {
        clip,
        bank,
        frame,
        facing: parse_enum::<Facing>(facing)?,
        scale,
        padding,
        canvas,
        format: parse_enum::<RenderFormat>(format)?,
        backdrop: parse_backdrop(backdrop)?,
        hide_layers: hide_layers.unwrap_or_default(),
        hide_symbols: hide_symbols.unwrap_or_default(),
        ..AnimRenderOptions::default()
    };
    future_into_py(
        py,
        blocking(move || {
            let build = BuildArchive {
                zip: &build_zip,
                textures: textures.as_deref(),
            };
            Ok(assets::render_anim(build, anim_zip.as_deref(), &opts)?)
        }),
    )
}

#[pyfunction]
pub(super) fn parse_recipes(py: Python<'_>, source: String) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_recipes(&source)))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_tech_tree(
    py: Python<'_>,
    constants: String,
    tuning: String,
) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_tech_tree(&constants, &tuning)))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_loot_tables(
    py: Python<'_>,
    source_path: String,
    source: String,
) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_loot_tables(&source_path, &source)))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_skins(py: Python<'_>, prefabs: String, clothing: String) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_skins(&prefabs, &clothing)))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_scrapbook(py: Python<'_>, source: String) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_scrapbook(&source)))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_characters(py: Python<'_>, source: String) -> PyResult<Vec<String>> {
    py.detach(move || assets::parse_characters(&source))
        .map_err(anyhow_error)
}

#[pyfunction]
pub(super) fn parse_loading_screens(py: Python<'_>, source: String) -> PyResult<PyJson> {
    py.detach(move || asset_json(assets::parse_loading_screens(&source)))
        .map_err(anyhow_error)
}

#[pyfunction]
#[pyo3(signature = (source, output, *, overwrite=false, strip_sdk_bundle=true, include_non_lua=true))]
pub(super) fn extract_scripts<'py>(
    py: Python<'py>,
    source: PathBuf,
    output: PathBuf,
    overwrite: bool,
    strip_sdk_bundle: bool,
    include_non_lua: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let opts = ExtractScriptsOptions {
        overwrite,
        strip_sdk_bundle,
        include_non_lua,
    };
    future_into_py(
        py,
        blocking(move || asset_json(assets::extract_scripts(&source, &output, &opts))),
    )
}

#[pyfunction]
pub(super) fn inspect_fsb(data: PyBackedBytes) -> PyResult<PyJson> {
    let info = assets::inspect_fsb(&data).map_err(anyhow_error)?;
    PyJson::serialize(info)
}

#[pyfunction]
#[pyo3(signature = (data, subsound, *, format="wav", bitrate=None))]
pub(super) fn transcode_fsb<'py>(
    py: Python<'py>,
    data: PyBackedBytes,
    subsound: &Bound<'_, PyAny>,
    format: &str,
    bitrate: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let subsound = parse_subsound(subsound)?;
    let encoding = audio_encoding(format, bitrate)?;
    future_into_py(
        py,
        blocking(move || Ok(FsbBank::parse(&data[..])?.transcode(subsound, encoding)?)),
    )
}

#[derive(FromPyObject)]
pub(super) enum BankSource {
    Bytes(PyBackedBytes),
    Path(PathBuf),
}

#[pyfunction]
#[pyo3(signature = (source, destination, *, format="wav", bitrate=None, overwrite=false))]
pub(super) fn extract_fsb<'py>(
    py: Python<'py>,
    source: BankSource,
    destination: PathBuf,
    format: &str,
    bitrate: Option<&Bound<'_, PyAny>>,
    overwrite: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let encoding = audio_encoding(format, bitrate)?;
    future_into_py(
        py,
        blocking(move || {
            let bank = match &source {
                BankSource::Bytes(bytes) => FsbBank::parse(&bytes[..])?,
                BankSource::Path(path) => FsbBank::open(path)?,
            };
            asset_json(bank.extract_to(destination, encoding, overwrite))
        }),
    )
}
