//! Cross-platform Don't Starve Together asset extraction, indexing, rendering,
//! and bidirectional conversion for textures, atlases, 2D skeletal animations,
//! localization catalogs, and Lua scripts.

mod anim;
mod atlas;
mod audio;
mod bitmap;
pub mod io;
mod ktex;
mod lua_meta;
mod po;
pub mod scripts;
mod store;

pub use anim::{
    AnimClipInfo, AnimInfo, AnimRenderOptions, AnimSet, BuildArchive, Facing, Frame,
    SymbolOverride, inspect_anim, render_anim, smallhash,
};
pub use atlas::{
    Atlas, AtlasElement, AtlasMatch, AtlasPackOptions, PackedAtlas, pack_atlas, parse_atlas,
    render_atlas_xml, slice_atlas_all, slice_atlas_element,
};
pub use audio::{
    AudioCodec, AudioEncoding, AudioExtractReport, AudioFormat, DecodedAudio, FsbBank, FsbInfo,
    MAX_DECODED_SAMPLES, MAX_FSB_BYTES, MAX_FSB_SUBSOUNDS, MAX_OPUS_BITRATE, MIN_OPUS_BITRATE,
    SubsoundInfo, SubsoundRef, encode_audio, inspect_fsb,
};
pub use bitmap::{BitmapFormat, Canvas, RenderFormat, decode_bitmap, encode_bitmap};
pub use image::RgbaImage;
pub use ktex::{
    AlphaMode, KtexDecodeOptions, KtexEncodeOptions, KtexHeader, MipmapInfo, PixelFormat,
    bitmap_to_ktex, decode_atlas_texture, decode_ktex, inspect_ktex, ktex_to_bitmap,
};
pub use lua_meta::{
    Ingredient, IngredientAmount, LoadingScreen, LootDrop, LootPool, LootTable, Recipe,
    ScrapbookEntry, Skin, TechTree, parse_characters, parse_loading_screens, parse_loot_tables,
    parse_recipes, parse_scrapbook, parse_skins, parse_tech_tree,
};
pub use po::{PoCatalog, PoEntry};
pub use scripts::{ExtractScriptsOptions, ExtractedScripts, extract_scripts};
pub use store::{
    AssetCatalog, AssetEntry, AssetOrigin, AssetStore, CatalogEntry, CatalogKind, ExtractOptions,
    ExtractReport, ListFilter, RenderOptions, RenderVariant, SourceKind, StoreInfo,
};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("asset not found: {0}")]
    NotFound(String),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("invalid asset format: {0}")]
    InvalidFormat(String),
    #[error("unsupported asset feature: {0}")]
    Unsupported(String),
    #[error("{resource} exceeds limit ({actual} > {limit})")]
    LimitExceeded {
        resource: &'static str,
        limit: u64,
        actual: u64,
    },
    #[error("conflict: {0}")]
    Conflict(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    pub(crate) fn invalid_path(message: impl Into<String>) -> Self {
        Self::InvalidPath(message.into())
    }

    pub(crate) fn invalid_format(message: impl Into<String>) -> Self {
        Self::InvalidFormat(message.into())
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }

    pub(crate) fn limit(resource: &'static str, limit: u64, actual: u64) -> Self {
        Self::LimitExceeded {
            resource,
            limit,
            actual,
        }
    }
}
