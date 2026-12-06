//! A selected map projection, independent of the save or generation process.
use std::{ops::Deref, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    CellDifference, ImageFormat, MapDifference, MapFields, RawMapView, RenderOptions, TerrainRegion,
};
use crate::Result;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MapView(RawMapView);

impl Deref for MapView {
    type Target = RawMapView;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<RawMapView> for MapView {
    fn from(view: RawMapView) -> Self {
        Self(view)
    }
}

impl From<MapView> for RawMapView {
    fn from(view: MapView) -> Self {
        view.0
    }
}

impl MapView {
    pub fn into_inner(self) -> RawMapView {
        self.0
    }

    pub fn render(&self, format: ImageFormat) -> Result<Vec<u8>> {
        self.render_with(format, &RenderOptions::default())
    }

    pub fn render_with(&self, format: ImageFormat, options: &RenderOptions) -> Result<Vec<u8>> {
        Ok(self.0.render(format, options)?)
    }

    pub fn compare(&self, other: &Self) -> Result<MapDifference> {
        self.compare_with(other, &MapFields::default())
    }

    pub fn compare_with(&self, other: &Self, fields: &MapFields) -> Result<MapDifference> {
        Ok(self.0.compare(other, fields)?)
    }

    pub fn compare_terrain_region(
        &self,
        other: &Self,
        region: &TerrainRegion,
    ) -> Result<CellDifference> {
        Ok(self.0.compare_terrain_region(other, region)?)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(self.0.to_cbor()?)
    }
}

pub fn decode(bytes: &[u8]) -> Result<MapView> {
    decode_with(bytes, &MapFields::default())
}

pub fn decode_with(bytes: &[u8], fields: &MapFields) -> Result<MapView> {
    Ok(super::decode_raw(bytes, fields)?.into())
}

#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    pub shard: Option<String>,
    pub snapshot_id: Option<u64>,
    pub fields: MapFields,
}

/// Read a standalone world file or encoded map.
pub async fn read(source: impl Into<PathBuf>) -> Result<MapView> {
    read_with(source, ReadOptions::default()).await
}

/// Select a shard when reading a cluster directory or archive.
pub async fn read_with(source: impl Into<PathBuf>, options: ReadOptions) -> Result<MapView> {
    Ok(super::read_path(
        source.into(),
        options.shard,
        options.snapshot_id,
        options.fields,
    )
    .await?
    .into())
}
