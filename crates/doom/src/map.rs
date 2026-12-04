//! Doom map (MAP01 ...) structures and binary parsing.
//!
//! Ported from rust-doom's `map` module (MIT, Copyright (c) 2014 Cristian
//! Coban). Doom coordinates are kept as `f32`; angles are stored as the raw
//! 16-bit BAM value and converted where needed.

use alloc::string::String;
use alloc::vec::Vec;

use crate::wad::{ReadAt, Wad, WadError};

/// One vertex (`VERTEXES`, 4 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
}

/// One sidedef (`SIDEDEFS`, 30 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideDef {
    pub x_offset: i16,
    pub y_offset: i16,
    pub sector: u16,
    pub upper: [u8; 8],
    pub lower: [u8; 8],
    pub middle: [u8; 8],
}

impl Default for SideDef {
    fn default() -> Self {
        Self {
            x_offset: 0,
            y_offset: 0,
            sector: u16::MAX,
            upper: [0; 8],
            lower: [0; 8],
            middle: [0; 8],
        }
    }
}

/// Linedef flags.
pub mod line_flags {
    pub const BLOCKING: u16 = 0x0001;
    pub const BLOCK_MONSTERS: u16 = 0x0002;
    pub const TWO_SIDED: u16 = 0x0004;
    pub const UPPER_UNPEGGED: u16 = 0x0008;
    pub const LOWER_UNPEGGED: u16 = 0x0010;
    pub const SECRET: u16 = 0x0020;
    pub const BLOCK_SOUND: u16 = 0x0040;
    pub const NEVER_MAP: u16 = 0x0080;
    pub const ALWAYS_MAP: u16 = 0x0100;
}

/// One linedef (`LINEDEFS`, 14 bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineDef {
    pub v1: u16,
    pub v2: u16,
    pub flags: u16,
    pub special: u16,
    pub tag: u16,
    pub sides: [u16; 2],
    pub bbox: [f32; 4],
}

impl LineDef {
    pub fn is_two_sided(&self) -> bool {
        self.flags & line_flags::TWO_SIDED != 0 && self.sides[1] != u16::MAX
    }
}

/// One sector (`SECTORS`, 26 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sector {
    pub floor_height: i16,
    pub ceiling_height: i16,
    pub floor_tex: [u8; 8],
    pub ceiling_tex: [u8; 8],
    pub light: u16,
    pub special: u16,
    pub tag: u16,
}

impl Default for Sector {
    fn default() -> Self {
        Self {
            floor_height: 0,
            ceiling_height: 128,
            floor_tex: [0; 8],
            ceiling_tex: [0; 8],
            light: 160,
            special: 0,
            tag: 0,
        }
    }
}

/// One seg (`SEGS`, 12 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg {
    pub v1: u16,
    pub v2: u16,
    pub angle: u16,
    pub linedef: u16,
    pub direction: u16,
    pub offset: i16,
}

/// One subsector (`SSECTORS`, 4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubSector {
    pub seg_count: u16,
    pub first_seg: u16,
    pub sector: u16,
}

/// One BSP node (`NODES`, 28 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub x: i16,
    pub y: i16,
    pub dx: i16,
    pub dy: i16,
    /// `[top, bottom, left, right]`.
    pub bbox: [i16; 8],
    /// High bit set: subsector index; clear: child node index.
    pub children: [u16; 2],
}

/// One thing (`THINGS`, 10 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thing {
    pub x: i16,
    pub y: i16,
    pub angle: u16,
    pub kind: u16,
    pub flags: u16,
}

/// A complete map with its BSP.
#[derive(Clone, Debug, Default)]
pub struct Level {
    pub name: String,
    pub vertices: Vec<Vertex>,
    pub linedefs: Vec<LineDef>,
    pub sidedefs: Vec<SideDef>,
    pub sectors: Vec<Sector>,
    pub segs: Vec<Seg>,
    pub subsectors: Vec<SubSector>,
    pub nodes: Vec<Node>,
    pub things: Vec<Thing>,
    /// Player 1 start (THINGS type 1), if present.
    pub player_start: Option<Thing>,
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn i16(&mut self) -> Result<i16, WadError> {
        let bytes = self
            .data
            .get(self.offset..self.offset + 2)
            .ok_or(WadError::BadMap)?;
        self.offset += 2;
        Ok(i16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u16(&mut self) -> Result<u16, WadError> {
        Ok(self.i16()? as u16)
    }

    fn name(&mut self) -> Result<[u8; 8], WadError> {
        let bytes = self
            .data
            .get(self.offset..self.offset + 8)
            .ok_or(WadError::BadMap)?;
        self.offset += 8;
        let mut name = [0u8; 8];
        name.copy_from_slice(bytes);
        Ok(name)
    }
}

impl Level {
    /// Load `MAP01` (or any `MAPxx`/`E1M1`) from an opened WAD.
    pub fn load<S: ReadAt>(wad: &mut Wad<S>, map_name: &str) -> Result<Self, WadError> {
        let marker = wad.find(map_name).ok_or(WadError::NoSuchMap)?;
        // Map sections are the lumps directly after the marker. Use indexed
        // search but bound it to the next map marker to avoid picking up a
        // same-named lump from a later map.
        let end = wad
            .lumps()
            .iter()
            .enumerate()
            .skip(marker + 1)
            .find(|(_, lump)| {
                let name = crate::wad::name_to_string(&lump.name);
                name.len() == 5
                    && (name.starts_with("MAP") || (name.starts_with('E') && name.contains('M')))
            })
            .map(|(index, _)| index)
            .unwrap_or(wad.lump_count());
        let find = |wad: &Wad<S>, name: &str| -> Result<usize, WadError> {
            wad.lumps()
                .iter()
                .enumerate()
                .take(end)
                .skip(marker + 1)
                .find(|(_, lump)| crate::wad::name_eq(&lump.name, name))
                .map(|(index, _)| index)
                .ok_or(WadError::BadMap)
        };

        let things_idx = find(wad, "THINGS")?;
        let linedefs_idx = find(wad, "LINEDEFS")?;
        let sidedefs_idx = find(wad, "SIDEDEFS")?;
        let vertexes_idx = find(wad, "VERTEXES")?;
        let segs_idx = find(wad, "SEGS")?;
        let ssectors_idx = find(wad, "SSECTORS")?;
        let nodes_idx = find(wad, "NODES")?;
        let sectors_idx = find(wad, "SECTORS")?;

        let vertices = parse_vertices(&wad.read_lump(vertexes_idx)?)?;
        let mut linedefs = parse_linedefs(&wad.read_lump(linedefs_idx)?, vertices.len())?;
        for line in &mut linedefs {
            let a = vertices[line.v1 as usize];
            let b = vertices[line.v2 as usize];
            line.bbox = [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)];
        }
        let sidedefs = parse_sidedefs(&wad.read_lump(sidedefs_idx)?)?;
        let sectors = parse_sectors(&wad.read_lump(sectors_idx)?)?;
        let things = parse_things(&wad.read_lump(things_idx)?)?;
        let segs = parse_segs(&wad.read_lump(segs_idx)?, vertices.len(), linedefs.len())?;
        let subsectors = parse_subsectors(
            &wad.read_lump(ssectors_idx)?,
            segs.len(),
            &segs,
            &linedefs,
            &sidedefs,
        )?;
        let nodes = parse_nodes(&wad.read_lump(nodes_idx)?, subsectors.len())?;

        if sectors.is_empty() || sectors.len() > u16::MAX as usize {
            return Err(WadError::BadMap);
        }
        let player_start = things.iter().find(|thing| thing.kind == 1).copied();

        Ok(Self {
            name: String::from(map_name),
            vertices,
            linedefs,
            sidedefs,
            sectors,
            segs,
            subsectors,
            nodes,
            things,
            player_start,
        })
    }

    /// Which side of `node` (0 = front/right, 1 = back/left) the point is on.
    pub fn point_side(node: &Node, x: f32, y: f32) -> u16 {
        let dx = node.dx as f32;
        let dy = node.dy as f32;
        let cross = dx * (y - node.y as f32) - dy * (x - node.x as f32);
        // Doom's partition space: the front (right) side is where the
        // cross product of direction and point vector is negative.
        if cross < 0.0 {
            0
        } else {
            1
        }
    }

    /// BSP point lookup: sector index containing `(x, y)`, if inside the map.
    pub fn point_sector(&self, x: f32, y: f32) -> Option<usize> {
        if self.nodes.is_empty() {
            return self.subsectors.first().map(|sub| sub.sector as usize);
        }
        let mut index = self.nodes.len() - 1;
        for _ in 0..(self.nodes.len() + 8) {
            let node = self.nodes.get(index)?;
            let side = Self::point_side(node, x, y) as usize;
            let child = node.children[side];
            if child & 0x8000 != 0 {
                let sub = self.subsectors.get((child & 0x7fff) as usize)?;
                return Some(sub.sector as usize);
            }
            index = child as usize;
        }
        None
    }

    /// World-space bounding box of the whole map.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for vertex in &self.vertices {
            min_x = min_x.min(vertex.x);
            min_y = min_y.min(vertex.y);
            max_x = max_x.max(vertex.x);
            max_y = max_y.max(vertex.y);
        }
        if self.vertices.is_empty() {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (min_x, min_y, max_x, max_y)
        }
    }

    /// Sector index on the front/back side of a linedef.
    pub fn line_sector(&self, line: &LineDef, side: usize) -> Option<usize> {
        let side_index = *line.sides.get(side)?;
        if side_index == u16::MAX {
            return None;
        }
        let sidedef = self.sidedefs.get(side_index as usize)?;
        (sidedef.sector != u16::MAX).then_some(sidedef.sector as usize)
    }

    /// Total triangle-free geometry sanity: every BSP child is in range.
    pub fn validate_bsp(&self) -> bool {
        for node in &self.nodes {
            for child in node.children {
                if child & 0x8000 != 0 {
                    if (child & 0x7fff) as usize >= self.subsectors.len() {
                        return false;
                    }
                } else if child as usize >= self.nodes.len() {
                    return false;
                }
            }
        }
        self.subsectors.iter().all(|sub| {
            (sub.first_seg as usize + sub.seg_count as usize) <= self.segs.len()
                && (sub.sector as usize) < self.sectors.len()
        })
    }
}

fn parse_vertices(data: &[u8]) -> Result<Vec<Vertex>, WadError> {
    if data.len() % 4 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 4;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        out.push(Vertex {
            x: reader.i16()? as f32,
            y: reader.i16()? as f32,
        });
    }
    Ok(out)
}

fn parse_linedefs(data: &[u8], vertex_count: usize) -> Result<Vec<LineDef>, WadError> {
    if data.len() % 14 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 14;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let v1 = reader.u16()?;
        let v2 = reader.u16()?;
        let flags = reader.u16()?;
        let special = reader.u16()?;
        let tag = reader.u16()?;
        let sides = [reader.u16()?, reader.u16()?];
        if v1 as usize >= vertex_count || v2 as usize >= vertex_count {
            return Err(WadError::BadMap);
        }
        out.push(LineDef {
            v1,
            v2,
            flags,
            special,
            tag,
            sides,
            bbox: [0.0; 4],
        });
    }
    Ok(out)
}

fn parse_sidedefs(data: &[u8]) -> Result<Vec<SideDef>, WadError> {
    if data.len() % 30 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 30;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let x_offset = reader.i16()?;
        let y_offset = reader.i16()?;
        let upper = reader.name()?;
        let lower = reader.name()?;
        let middle = reader.name()?;
        let sector = reader.u16()?;
        out.push(SideDef {
            x_offset,
            y_offset,
            sector,
            upper,
            lower,
            middle,
        });
    }
    Ok(out)
}

fn parse_sectors(data: &[u8]) -> Result<Vec<Sector>, WadError> {
    if data.len() % 26 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 26;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let floor_height = reader.i16()?;
        let ceiling_height = reader.i16()?;
        let floor_tex = reader.name()?;
        let ceiling_tex = reader.name()?;
        let light = reader.u16()?;
        let special = reader.u16()?;
        let tag = reader.u16()?;
        out.push(Sector {
            floor_height,
            ceiling_height,
            floor_tex,
            ceiling_tex,
            light,
            special,
            tag,
        });
    }
    Ok(out)
}

fn parse_things(data: &[u8]) -> Result<Vec<Thing>, WadError> {
    if data.len() % 10 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 10;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        out.push(Thing {
            x: reader.i16()?,
            y: reader.i16()?,
            angle: reader.u16()?,
            kind: reader.u16()?,
            flags: reader.u16()?,
        });
    }
    Ok(out)
}

fn parse_segs(
    data: &[u8],
    vertex_count: usize,
    linedef_count: usize,
) -> Result<Vec<Seg>, WadError> {
    if data.len() % 12 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 12;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let v1 = reader.u16()?;
        let v2 = reader.u16()?;
        let angle = reader.u16()?;
        let linedef = reader.u16()?;
        let direction = reader.u16()?;
        let offset = reader.i16()?;
        if v1 as usize >= vertex_count
            || v2 as usize >= vertex_count
            || linedef as usize >= linedef_count
        {
            return Err(WadError::BadMap);
        }
        out.push(Seg {
            v1,
            v2,
            angle,
            linedef,
            direction,
            offset,
        });
    }
    Ok(out)
}

fn parse_subsectors(
    data: &[u8],
    seg_count: usize,
    segs: &[Seg],
    linedefs: &[LineDef],
    sidedefs: &[SideDef],
) -> Result<Vec<SubSector>, WadError> {
    if data.len() % 4 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 4;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let seg_count_raw = reader.u16()?;
        let first_seg = reader.u16()?;
        if first_seg as usize + seg_count_raw as usize > seg_count {
            return Err(WadError::BadMap);
        }
        // The subsector's sector is the front sector of its first seg.
        let sector = segs
            .get(first_seg as usize)
            .and_then(|seg| linedefs.get(seg.linedef as usize))
            .and_then(|line| {
                let side = if segs[first_seg as usize].direction == 0 {
                    0
                } else {
                    1
                };
                let side_index = *line.sides.get(side)?;
                sidedefs.get(side_index as usize)
            })
            .map(|side| side.sector)
            .unwrap_or(u16::MAX);
        out.push(SubSector {
            seg_count: seg_count_raw,
            first_seg,
            sector,
        });
    }
    Ok(out)
}

fn parse_nodes(data: &[u8], subsector_count: usize) -> Result<Vec<Node>, WadError> {
    if data.len() % 28 != 0 {
        return Err(WadError::BadMap);
    }
    let count = data.len() / 28;
    let mut out = Vec::with_capacity(count);
    let mut reader = Reader::new(data);
    for _ in 0..count {
        let x = reader.i16()?;
        let y = reader.i16()?;
        let dx = reader.i16()?;
        let dy = reader.i16()?;
        let mut bbox = [0i16; 8];
        for value in &mut bbox {
            *value = reader.i16()?;
        }
        let children = [reader.u16()?, reader.u16()?];
        for child in children {
            if child & 0x8000 != 0 && (child & 0x7fff) as usize >= subsector_count {
                return Err(WadError::BadMap);
            }
        }
        out.push(Node {
            x,
            y,
            dx,
            dy,
            bbox,
            children,
        });
    }
    Ok(out)
}
