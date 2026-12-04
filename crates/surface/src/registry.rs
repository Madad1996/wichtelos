//! Surface registry with buffer validation and damage tracking.

use alloc::string::String;
use alloc::vec::Vec;

use crate::wire::{Rect, FORMAT_XRGB8888};

pub type SurfaceId = u32;

/// A shared-memory buffer attached to a surface (`SCM_RIGHTS` fd).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buffer {
    pub fd: i32,
    pub offset: u32,
    pub stride: u32,
    pub size: usize,
}

impl Buffer {
    /// Bytes needed for `height` rows with this stride.
    pub fn required(&self, height: u32) -> u64 {
        self.offset as u64 + self.stride as u64 * height as u64
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceInfo {
    pub id: SurfaceId,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub title: String,
    pub buffer: Option<Buffer>,
    /// Accumulated damage since the last commit.
    pub damage: Rect,
    /// A frame was committed and is waiting for the compositor.
    pub committed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryError {
    DuplicateId,
    UnknownId,
    InvalidSize,
    InvalidFormat,
    InvalidStride,
    BufferTooSmall,
    BufferMissing,
}

/// Maximum surface dimension and a total-pixel bound (64 MiB at 4 B/px).
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Default)]
pub struct Registry {
    surfaces: Vec<SurfaceInfo>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &SurfaceInfo> {
        self.surfaces.iter()
    }

    pub fn get(&self, id: SurfaceId) -> Option<&SurfaceInfo> {
        self.surfaces.iter().find(|surface| surface.id == id)
    }

    pub fn get_mut(&mut self, id: SurfaceId) -> Option<&mut SurfaceInfo> {
        self.surfaces.iter_mut().find(|surface| surface.id == id)
    }

    pub fn create(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        format: u32,
    ) -> Result<(), RegistryError> {
        if self.get(id).is_some() {
            return Err(RegistryError::DuplicateId);
        }
        if width == 0
            || height == 0
            || width > MAX_SIDE
            || height > MAX_SIDE
            || (width as u64 * height as u64) > MAX_PIXELS
        {
            return Err(RegistryError::InvalidSize);
        }
        if format != FORMAT_XRGB8888 {
            return Err(RegistryError::InvalidFormat);
        }
        self.surfaces.push(SurfaceInfo {
            id,
            width,
            height,
            format,
            title: String::new(),
            buffer: None,
            damage: Rect::default(),
            committed: false,
        });
        Ok(())
    }

    /// Attach a shared buffer and validate stride/offset/size.
    pub fn attach(&mut self, id: SurfaceId, buffer: Buffer) -> Result<(), RegistryError> {
        let surface = self.get_mut(id).ok_or(RegistryError::UnknownId)?;
        // Wire contract: stride is in BYTES, >= width*4 (padding allowed).
        let minimum_stride = surface.width.saturating_mul(4);
        if buffer.stride < minimum_stride || buffer.stride % 4 != 0 {
            return Err(RegistryError::InvalidStride);
        }
        if buffer.required(surface.height) > buffer.size as u64 {
            return Err(RegistryError::BufferTooSmall);
        }
        surface.buffer = Some(buffer);
        Ok(())
    }

    /// Accumulate damage (clipped to the surface).
    pub fn damage(&mut self, id: SurfaceId, rect: Rect) -> Result<(), RegistryError> {
        let surface = self.get_mut(id).ok_or(RegistryError::UnknownId)?;
        let Some(clipped) = rect.clip(surface.width, surface.height) else {
            return Ok(());
        };
        surface.damage = surface.damage.union(&clipped);
        Ok(())
    }

    /// Mark a committed frame; returns the damage to copy and clears it.
    pub fn commit(&mut self, id: SurfaceId) -> Result<Rect, RegistryError> {
        let surface = self.get_mut(id).ok_or(RegistryError::UnknownId)?;
        if surface.buffer.is_none() {
            return Err(RegistryError::BufferMissing);
        }
        let damage = surface.damage;
        surface.committed = true;
        surface.damage = Rect::default();
        Ok(damage)
    }

    pub fn set_title(&mut self, id: SurfaceId, title: &str) -> Result<(), RegistryError> {
        let surface = self.get_mut(id).ok_or(RegistryError::UnknownId)?;
        let mut end = title.len().min(crate::wire::MAX_TITLE);
        while end > 0 && !title.is_char_boundary(end) {
            end -= 1;
        }
        surface.title.clear();
        surface.title.push_str(&title[..end]);
        Ok(())
    }

    pub fn destroy(&mut self, id: SurfaceId) -> Result<(), RegistryError> {
        let index = self
            .surfaces
            .iter()
            .position(|surface| surface.id == id)
            .ok_or(RegistryError::UnknownId)?;
        self.surfaces.remove(index);
        Ok(())
    }
}
