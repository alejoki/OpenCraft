use std::collections::VecDeque;
use std::sync::Arc;

use crossbeam_channel::{unbounded, Receiver, Sender};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::content::faces::BlockFaces;
use crate::content::WorldgenRule;
use crate::mesh::greedy::{mesh_chunk_with, PaddedChunk};
use crate::mesh::quad::ChunkMesh;
use crate::world::block::BlockId;
use crate::world::chunk::{linear_index, world_to_chunk_and_local, Chunk, ChunkPos, CHUNK_SIZE};
use crate::world::light::{self, LightGrid};
use crate::world::persistence::ChunkEditMap;
use crate::world::season::Season;
use crate::world::terrain::{generate_chunk_with_context, WorldGenContext, DEFAULT_WORLD_SEED};
use crate::world::village::VillageCatalog;

use opencraft_worldgen::structure::StructureCatalog;

pub const MIN_CHUNK_Y: i32 = -1;
pub const MAX_CHUNK_Y: i32 = 4;

pub struct WorldManager {
    /// Resident chunks, shared behind `Arc` so a light or mesh job can take a
    /// consistent snapshot of the block data with an O(1) handle clone instead
    /// of deep-cloning up to 54 block arrays on the frame thread.
    ///
    /// Ownership rule: mutation goes through `Arc::make_mut`, so a snapshot
    /// held by an in-flight job keeps its pre-edit blocks (copy-on-write). Do
    /// not put the `Arc` inside `Chunk`/`ChunkStorage`; that would add an
    /// atomic uniqueness check to every generated block and every light BFS
    /// cell.
    chunks: FxHashMap<ChunkPos, Arc<Chunk>>,
    pending_gen: FxHashSet<ChunkPos>,
    pending_mesh: FxHashSet<ChunkPos>,
    meshed_chunks: FxHashSet<ChunkPos>,
    dirty_mesh_queue: FxHashSet<ChunkPos>,
    /// Per-chunk sky-light grids (D038/D044). Derived data only: never
    /// persisted, recomputed deterministically from chunks + edits.
    light_grids: FxHashMap<ChunkPos, Arc<LightGrid>>,
    gen_tx: Sender<(ChunkPos, Chunk)>,
    gen_rx: Receiver<(ChunkPos, Chunk)>,
    /// `None` is a completed job that produced no geometry (a volume with no
    /// solid or liquid cells): it still marks the chunk meshed, but uploads no
    /// GPU mesh. This is the worker-side equivalent of the old frame-thread
    /// fast skip.
    mesh_tx: Sender<(ChunkPos, Option<ChunkMesh>)>,
    mesh_rx: Receiver<(ChunkPos, Option<ChunkMesh>)>,
    /// Completed columns waiting for a worker slot. `queued_light` is the
    /// de-dupe companion; the deque is FIFO so a column triggered later can
    /// never be dispatched (and therefore snapshotted) before an earlier one.
    pending_light: VecDeque<(i32, i32, u64)>,
    queued_light: FxHashSet<(i32, i32)>,
    /// Columns whose light region is currently being computed on rayon.
    light_inflight: FxHashSet<(i32, i32)>,
    light_tx: Sender<LightJobResult>,
    light_rx: Receiver<LightJobResult>,
    /// Monotonic dispatch sequence per column. A later result must win over
    /// an earlier one even when workers finish out of order (an older result
    /// may have read a still-loading neighbour column as air and be over-lit).
    next_light_seq: u64,
    light_applied_seq: FxHashMap<(i32, i32), u64>,
    /// Bumped on every block edit. In-flight results from before the edit may
    /// carry pre-edit blocks, so their grids are discarded rather than allowed
    /// to overwrite the edit path's synchronous light recompute.
    light_epoch: u64,
    render_distance: i32,
    last_center: Option<ChunkPos>,
    spiral_offsets: Vec<(i32, i32)>,
    world_seed: u32,
    chunk_edits: ChunkEditMap,
    unsaved_changes: bool,
    /// Season the resident chunk contents were generated under.
    ///
    /// Chunks are persisted only as `chunk_edits`, so every resident chunk was
    /// generated under exactly one season: this single value keys all
    /// generation staleness. A change starts one rollover wave.
    generation_season: Season,
    /// Target season of an in-flight rollover wave (`None` at rest).
    season_rollover_target: Option<Season>,
    /// Resident positions awaiting seasonal regeneration for the in-flight
    /// wave, nearest-to-center first, so the player's surroundings change
    /// before the horizon does.
    season_rollover: VecDeque<ChunkPos>,
    /// Positions whose in-flight generation result is a seasonal replacement
    /// rather than a first load. Exactly the rollover dispatches, so a result
    /// is only ever swapped in place when the wave produced it.
    season_rollover_inflight: FxHashSet<ChunkPos>,
    /// Flat face-layer table every mesh job resolves against. Shared behind
    /// `Arc` so a rayon job clones a pointer, never the table or the content
    /// registry. The built-in table is the default; a session with a pack
    /// stack installs the registry-derived table through `set_block_faces`.
    block_faces: Arc<BlockFaces>,
    /// Resolved pack worldgen rules, in authored stack order. Shared behind
    /// `Arc` for the same reason as `block_faces`: every generation job clones
    /// a pointer, never the rule list or the content registry. The default is
    /// an empty slice, which makes generation byte-identical to the built-in
    /// `generate_chunk_seeded` path.
    worldgen_rules: Arc<[WorldgenRule]>,
    /// Accepted village catalog generation plans against, when the session
    /// installed one. Shared behind `Arc` for the same reason as `block_faces`
    /// and `worldgen_rules`: every generation job clones a pointer, never the
    /// catalog. `None` reproduces the pre-M015 generator exactly.
    village_catalog: Option<Arc<VillageCatalog>>,
    /// Accepted structure catalog generation reads oak and ruin prefabs from,
    /// when the session installed one. `None` is the compile-time builtin
    /// master: every headless path and every pre-M019 world keeps generating
    /// identical trees and ruins. Shared behind `Arc` for the same reason as
    /// `village_catalog` (one pointer clone per job, never a catalog copy).
    structure_catalog: Option<Arc<StructureCatalog>>,
    /// World column of the projected spawn, cached once by the session.
    ///
    /// The village planner needs it to reject plans inside
    /// `VILLAGE_SPAWN_EXCLUSION`, and deriving it runs the bounded 512-ring
    /// `find_spawn_column` land search. That search must never run on a rayon
    /// worker (or once per chunk), so this is supplied at install time and
    /// only copied per job. `None` together with a catalog makes generation
    /// fall back to the planner's own bounded search, which is what a caller
    /// that never installed a spawn column asked for.
    village_spawn_column: Option<(i32, i32)>,
}

/// Result of one rayon sky-light job. Produced entirely off the frame thread;
/// `update_streaming` only inserts the finished grids.
struct LightJobResult {
    /// The complete column whose completion queued the job.
    trigger: (i32, i32),
    seq: u64,
    epoch: u64,
    grids: FxHashMap<ChunkPos, LightGrid>,
    /// Columns that were complete in the worker's block snapshot. Only these
    /// may receive a grid: a column that completed after the snapshot would
    /// otherwise be lit from a view that still read its missing chunks as air
    /// and stored an over-lit grid.
    complete_columns: FxHashSet<(i32, i32)>,
}

/// Recompute sky light for a 3x3 column region from an owned chunk snapshot.
///
/// This mirrors `WorldManager::compute_light_region`'s out-of-range semantics
/// exactly; the only difference is that the block source is the detached map
/// the frame thread handed to rayon, so the worker never touches manager state.
fn compute_light_region_snapshot(
    chunks: &FxHashMap<ChunkPos, Arc<Chunk>>,
    cx0: i32,
    cx1: i32,
    cz0: i32,
    cz1: i32,
) -> FxHashMap<ChunkPos, LightGrid> {
    light::compute_region_light(
        |wx, wy, wz| {
            if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
                return BlockId::Bedrock;
            }
            if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
                return BlockId::Air;
            }
            let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
            chunks
                .get(&cpos)
                .map_or(BlockId::Air, |chunk| chunk.get(lx, ly, lz))
        },
        cx0,
        cx1,
        cz0,
        cz1,
    )
}

/// Per-frame ceilings for the light pipeline. Grid application is cheap (map
/// inserts plus mesh-queue dirt) but result payloads are large; dispatch is
/// limited because snapshotting still touches up to 54 map entries on the frame
/// thread (the block arrays themselves are `Arc`-shared, so each is a handle
/// clone, not a deep copy). The mesh path follows the same rule after MEM243/
/// D072: the frame thread only snapshots `Arc`s and dispatches, while the 34^3
/// padded assembly and greedy mesh both run on the rayon worker. Both budgets
/// are well below the MEM229 8 ms p95 budget.
const LIGHT_RESULT_DRAIN_BUDGET: usize = 8;
const LIGHT_DISPATCH_BUDGET: usize = 4;

/// Per-frame ceiling for completed meshes handed back to the renderer. Public
/// to the tests through the module so the bounded-wave proof pins the real
/// budget instead of a copy of its literal.
const MESH_DRAIN_BUDGET: usize = 32;

/// Cap on generation jobs in flight (player-driven loads and seasonal rollover
/// replacements share it, so a wave can never flood the pool).
const PENDING_GEN_CAP: usize = 96;

/// Per-frame ceiling for seasonal rollover replacements. Named to mirror
/// `LIGHT_DISPATCH_BUDGET`; 32 matches the generation dispatch cap, so a
/// season change is spread over at least ceil(resident / 32) frames instead of
/// remeshing the whole world in one frame.
const SEASON_ROLLOVER_BUDGET: usize = 32;

/// Build the one [`WorldGenContext`] both production dispatch sites use.
///
/// Extracted so the initial-load and season-rollover closures cannot drift
/// apart: a rollover missing the catalog would silently erase villages on the
/// first season change.
fn gen_context<'a>(
    rules: &'a [WorldgenRule],
    villages: Option<&'a VillageCatalog>,
    spawn_column: Option<(i32, i32)>,
    structures: Option<&'a StructureCatalog>,
) -> WorldGenContext<'a> {
    WorldGenContext {
        rules,
        villages,
        spawn_column,
        structures,
    }
}

fn build_spiral_offsets(radius: i32) -> Vec<(i32, i32)> {
    // One extra ring beyond render_distance supplied the 6 face neighbours for
    // meshing. Meshing now also needs sky light in the 3x3 column neighborhood
    // (face halos plus the 12 edge strips), so load a second extra ring: that
    // keeps the diagonal neighbour columns of chunks on the render-distance
    // circle generated (and therefore light-ready) instead of leaving a
    // permanently unmeshed ring at the 45-degree edge.
    let gen_radius = radius + 2;
    let mut offsets = Vec::with_capacity(((gen_radius * 2 + 1) * (gen_radius * 2 + 1)) as usize);
    for dz in -gen_radius..=gen_radius {
        for dx in -gen_radius..=gen_radius {
            if dx * dx + dz * dz <= gen_radius * gen_radius + 1 {
                offsets.push((dx, dz));
            }
        }
    }
    offsets.sort_by_key(|&(dx, dz)| dx * dx + dz * dz);
    offsets
}

/// Immutable `Arc` view of everything a mesh job reads for one chunk.
///
/// The frame thread builds this with O(1) handle clones; the rayon worker then
/// assembles the padded volume without ever touching `WorldManager` state.
///
/// Sufficiency proof for the 3x3x3 window (`pos +/- 1` on x, y and z): the six
/// face halos use `+/-1` on exactly one axis, and the 12 edge strips span chunk
/// offsets `-1..=+1` on the third axis while the other two axes stay on `+/-1`.
/// Every read `build_padded_from_snapshot` performs therefore lands inside the
/// 27 collected positions.
struct MeshSnapshot {
    pos: ChunkPos,
    chunks: FxHashMap<ChunkPos, Arc<Chunk>>,
    light: FxHashMap<ChunkPos, Arc<LightGrid>>,
}

impl MeshSnapshot {
    /// Mirrors `WorldManager::get_block`: below the world is bedrock, above is
    /// air, and an absent chunk reads as air.
    #[inline]
    fn get_block(&self, wx: i32, wy: i32, wz: i32) -> BlockId {
        if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
            return BlockId::Bedrock;
        }
        if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
            return BlockId::Air;
        }
        let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
        self.chunks
            .get(&cpos)
            .map_or(BlockId::Air, |chunk| chunk.get(lx, ly, lz))
    }

    /// Mirrors `WorldManager::light_at_world`: below the world is dark, above is
    /// full sky light, and an absent grid falls back to full sky light.
    #[inline]
    fn light_at_world(&self, wx: i32, wy: i32, wz: i32) -> u8 {
        if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
            return 0;
        }
        if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
            return light::MAX_SKY_LIGHT;
        }
        let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
        self.light
            .get(&cpos)
            .map_or(light::MAX_SKY_LIGHT, |grid| grid.get(lx, ly, lz))
    }

    /// Mirrors `WorldManager::has_all_face_neighbors`: same six directions and
    /// the same skip for a y neighbour outside `MIN_CHUNK_Y..=MAX_CHUNK_Y`.
    fn has_all_face_neighbors(&self, pos: ChunkPos) -> bool {
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let ny = pos.y + dy;
            if !(MIN_CHUNK_Y..=MAX_CHUNK_Y).contains(&ny) {
                continue;
            }
            let npos = ChunkPos::new(pos.x + dx, ny, pos.z + dz);
            if !self.chunks.contains_key(&npos) {
                return false;
            }
        }
        true
    }
}

/// Assemble the 34^3 padded volume for `snapshot.pos` entirely from the
/// snapshotted `Arc` handles.
///
/// Extracted from `WorldManager::build_padded_chunk` so the heavy work runs on
/// the rayon mesh worker (MEM243/D072) instead of the frame thread, where the
/// S08 profile measured it at ~63% of dispatch time.
fn build_padded_from_snapshot(snapshot: &MeshSnapshot) -> PaddedChunk {
    let pos = snapshot.pos;
    let center = snapshot
        .chunks
        .get(&pos)
        .expect("mesh snapshot always contains its center chunk");

    // Fast path: uniform air chunk produces zero faces
    if center.is_uniform() == Some(BlockId::Air) {
        return PaddedChunk::new_empty();
    }

    let mut padded = PaddedChunk::from_center_only(center);

    // Copy 6 face halos directly from neighbor chunks
    let cs = CHUNK_SIZE;
    // +X (px = 33, lx = 0) and -X (px = 0, lx = 31)
    if let Some(nx_pos) = snapshot.chunks.get(&ChunkPos::new(pos.x + 1, pos.y, pos.z)) {
        if nx_pos.is_uniform() != Some(BlockId::Air) {
            for ly in 0..cs {
                for lz in 0..cs {
                    padded.set(cs + 1, ly + 1, lz + 1, nx_pos.get(0, ly, lz));
                }
            }
        }
    }
    if let Some(nx_neg) = snapshot.chunks.get(&ChunkPos::new(pos.x - 1, pos.y, pos.z)) {
        if nx_neg.is_uniform() != Some(BlockId::Air) {
            for ly in 0..cs {
                for lz in 0..cs {
                    padded.set(0, ly + 1, lz + 1, nx_neg.get(cs - 1, ly, lz));
                }
            }
        }
    }

    // +Y (py = 33, ly = 0) and -Y (py = 0, ly = 31)
    if pos.y < MAX_CHUNK_Y {
        if let Some(ny_pos) = snapshot.chunks.get(&ChunkPos::new(pos.x, pos.y + 1, pos.z)) {
            if ny_pos.is_uniform() != Some(BlockId::Air) {
                for lz in 0..cs {
                    for lx in 0..cs {
                        padded.set(lx + 1, cs + 1, lz + 1, ny_pos.get(lx, 0, lz));
                    }
                }
            }
        }
    }
    if pos.y > MIN_CHUNK_Y {
        if let Some(ny_neg) = snapshot.chunks.get(&ChunkPos::new(pos.x, pos.y - 1, pos.z)) {
            if ny_neg.is_uniform() != Some(BlockId::Air) {
                for lz in 0..cs {
                    for lx in 0..cs {
                        padded.set(lx + 1, 0, lz + 1, ny_neg.get(lx, cs - 1, lz));
                    }
                }
            }
        }
    } else {
        // Below MIN_CHUNK_Y is solid bedrock
        for lz in 0..cs {
            for lx in 0..cs {
                padded.set(lx + 1, 0, lz + 1, BlockId::Bedrock);
            }
        }
    }

    // +Z (pz = 33, lz = 0) and -Z (pz = 0, lz = 31)
    if let Some(nz_pos) = snapshot.chunks.get(&ChunkPos::new(pos.x, pos.y, pos.z + 1)) {
        if nz_pos.is_uniform() != Some(BlockId::Air) {
            for ly in 0..cs {
                for lx in 0..cs {
                    padded.set(lx + 1, ly + 1, cs + 1, nz_pos.get(lx, ly, 0));
                }
            }
        }
    }
    if let Some(nz_neg) = snapshot.chunks.get(&ChunkPos::new(pos.x, pos.y, pos.z - 1)) {
        if nz_neg.is_uniform() != Some(BlockId::Air) {
            for ly in 0..cs {
                for lx in 0..cs {
                    padded.set(lx + 1, ly + 1, 0, nz_neg.get(lx, ly, cs - 1));
                }
            }
        }
    }

    // Sky light mirrors the voxel halo geometry exactly: the center grid
    // fills the inner 32^3, the 6 face halos come from the neighbour chunk
    // grids, and the 12 edge strips use the world-space light accessor.
    if let Some(grid) = snapshot.light.get(&pos) {
        for ly in 0..cs {
            for lz in 0..cs {
                for lx in 0..cs {
                    padded.set_light(lx + 1, ly + 1, lz + 1, grid.get(lx, ly, lz));
                }
            }
        }
    }

    // +X (px = 33, lx = 0) and -X (px = 0, lx = 31)
    if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x + 1, pos.y, pos.z)) {
        for ly in 0..cs {
            for lz in 0..cs {
                padded.set_light(cs + 1, ly + 1, lz + 1, grid.get(0, ly, lz));
            }
        }
    }
    if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x - 1, pos.y, pos.z)) {
        for ly in 0..cs {
            for lz in 0..cs {
                padded.set_light(0, ly + 1, lz + 1, grid.get(cs - 1, ly, lz));
            }
        }
    }

    // +Y (py = 33, ly = 0) and -Y (py = 0, ly = 31)
    if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x, pos.y + 1, pos.z)) {
        for lz in 0..cs {
            for lx in 0..cs {
                padded.set_light(lx + 1, cs + 1, lz + 1, grid.get(lx, 0, lz));
            }
        }
    }
    if pos.y > MIN_CHUNK_Y {
        if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x, pos.y - 1, pos.z)) {
            for lz in 0..cs {
                for lx in 0..cs {
                    padded.set_light(lx + 1, 0, lz + 1, grid.get(lx, cs - 1, lz));
                }
            }
        }
    } else {
        // Below MIN_CHUNK_Y is opaque bedrock, so no sky light reaches it.
        for lz in 0..cs {
            for lx in 0..cs {
                padded.set_light(lx + 1, 0, lz + 1, 0);
            }
        }
    }

    // +Z (pz = 33, lz = 0) and -Z (pz = 0, lz = 31)
    if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x, pos.y, pos.z + 1)) {
        for ly in 0..cs {
            for lx in 0..cs {
                padded.set_light(lx + 1, ly + 1, cs + 1, grid.get(lx, ly, 0));
            }
        }
    }
    if let Some(grid) = snapshot.light.get(&ChunkPos::new(pos.x, pos.y, pos.z - 1)) {
        for ly in 0..cs {
            for lx in 0..cs {
                padded.set_light(lx + 1, ly + 1, 0, grid.get(lx, ly, cs - 1));
            }
        }
    }

    // Populate 12 edge strips for seamless corner AO across chunk borders
    let base_wx = pos.x * cs as i32;
    let base_wy = pos.y * cs as i32;
    let base_wz = pos.z * cs as i32;
    for i in 0..=cs + 1 {
        for &(px, py) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let b = snapshot.get_block(
                base_wx + px as i32 - 1,
                base_wy + py as i32 - 1,
                base_wz + i as i32 - 1,
            );
            padded.set(px, py, i, b);
        }
        for &(px, pz) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let b = snapshot.get_block(
                base_wx + px as i32 - 1,
                base_wy + i as i32 - 1,
                base_wz + pz as i32 - 1,
            );
            padded.set(px, i, pz, b);
        }
        for &(py, pz) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let b = snapshot.get_block(
                base_wx + i as i32 - 1,
                base_wy + py as i32 - 1,
                base_wz + pz as i32 - 1,
            );
            padded.set(i, py, pz, b);
        }
    }

    // ... and the matching light edge strips, through the grid map. Missing
    // grids fall back to full light (see `light_at_world`).
    for i in 0..=cs + 1 {
        for &(px, py) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let l = snapshot.light_at_world(
                base_wx + px as i32 - 1,
                base_wy + py as i32 - 1,
                base_wz + i as i32 - 1,
            );
            padded.set_light(px, py, i, l);
        }
        for &(px, pz) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let l = snapshot.light_at_world(
                base_wx + px as i32 - 1,
                base_wy + i as i32 - 1,
                base_wz + pz as i32 - 1,
            );
            padded.set_light(px, i, pz, l);
        }
        for &(py, pz) in &[(0, 0), (cs + 1, 0), (0, cs + 1), (cs + 1, cs + 1)] {
            let l = snapshot.light_at_world(
                base_wx + i as i32 - 1,
                base_wy + py as i32 - 1,
                base_wz + pz as i32 - 1,
            );
            padded.set_light(i, py, pz, l);
        }
    }

    padded
}

impl WorldManager {
    pub fn new(render_distance: i32) -> Self {
        Self::with_seed_and_edits(render_distance, DEFAULT_WORLD_SEED, ChunkEditMap::default())
    }

    pub fn with_seed_and_edits(render_distance: i32, seed: u32, chunk_edits: ChunkEditMap) -> Self {
        let rd = render_distance.clamp(
            crate::settings::RENDER_DISTANCE_MIN,
            crate::settings::RENDER_DISTANCE_MAX,
        );
        let (gen_tx, gen_rx) = unbounded();
        let (mesh_tx, mesh_rx) = unbounded();
        let (light_tx, light_rx) = unbounded();
        Self {
            chunks: FxHashMap::default(),
            pending_gen: FxHashSet::default(),
            pending_mesh: FxHashSet::default(),
            meshed_chunks: FxHashSet::default(),
            dirty_mesh_queue: FxHashSet::default(),
            light_grids: FxHashMap::default(),
            gen_tx,
            gen_rx,
            mesh_tx,
            mesh_rx,
            pending_light: VecDeque::new(),
            queued_light: FxHashSet::default(),
            light_inflight: FxHashSet::default(),
            light_tx,
            light_rx,
            next_light_seq: 0,
            light_applied_seq: FxHashMap::default(),
            light_epoch: 0,
            render_distance: rd,
            last_center: None,
            spiral_offsets: build_spiral_offsets(rd),
            world_seed: seed,
            chunk_edits,
            unsaved_changes: false,
            // Blanket-absent baseline, matching terrain.rs's unseeded
            // `generate_chunk` default: a fresh world starts in Summer and its
            // first season rollover is planned against that.
            generation_season: Season::Summer,
            season_rollover_target: None,
            season_rollover: VecDeque::new(),
            season_rollover_inflight: FxHashSet::default(),
            block_faces: BlockFaces::builtin(),
            worldgen_rules: Arc::from([]),
            village_catalog: None,
            structure_catalog: None,
            village_spawn_column: None,
        }
    }

    /// Replaces the face-layer table used by every subsequent mesh job.
    ///
    /// Callers install it once at session construction, before any chunk is
    /// meshed, so a resident chunk is never meshed half through one table and
    /// half through another. Already-meshed chunks keep their old quads until
    /// the next remesh; the session boundary is the only supported swap.
    pub fn set_block_faces(&mut self, faces: Arc<BlockFaces>) {
        self.block_faces = faces;
    }

    /// The face-layer table this manager meshes against.
    #[inline]
    pub fn block_faces(&self) -> &Arc<BlockFaces> {
        &self.block_faces
    }

    /// Replaces the pack worldgen rules used by every subsequent generation.
    ///
    /// Installed once at session construction, alongside [`Self::set_block_faces`],
    /// before any chunk is generated. An empty slice restores the built-in
    /// generation path exactly.
    pub fn set_worldgen_rules(&mut self, rules: Arc<[WorldgenRule]>) {
        self.worldgen_rules = rules;
    }

    /// The pack worldgen rules this manager generates against.
    #[inline]
    pub fn worldgen_rules(&self) -> &Arc<[WorldgenRule]> {
        &self.worldgen_rules
    }

    /// Replaces the accepted village catalog used by every subsequent
    /// generation, together with the world spawn column it plans against.
    ///
    /// Installed once at session construction, alongside
    /// [`Self::set_block_faces`] and [`Self::set_worldgen_rules`], before any
    /// chunk is generated; the session boundary is the only supported swap.
    /// The same installation must be repeated at every create/load swap, or the
    /// first season rollover would regenerate village chunks without the
    /// catalog and silently erase every village.
    ///
    /// `spawn_column` is the cached projected spawn (the session derives it
    /// once); it is never recomputed per chunk or on a rayon worker. Without a
    /// catalog it is inert. A `None` catalog reproduces the pre-M015 generator
    /// exactly.
    pub fn set_village_catalog(&mut self, catalog: Arc<VillageCatalog>, spawn_column: (i32, i32)) {
        self.village_catalog = Some(catalog);
        self.village_spawn_column = Some(spawn_column);
    }

    /// The village catalog this manager generates against, if one was installed.
    #[inline]
    pub fn village_catalog(&self) -> Option<&Arc<VillageCatalog>> {
        self.village_catalog.as_ref()
    }

    /// Replaces the accepted structure catalog used by every subsequent
    /// generation.
    ///
    /// Installed once at session construction and re-installed at every
    /// create/load swap, next to [`Self::set_village_catalog`]. A season
    /// rollover regenerates ruins and oaks from this catalog, so a missing
    /// install would silently fall back to the builtin master. `None` restores
    /// the builtin path exactly.
    pub fn set_structure_catalog(&mut self, catalog: Option<Arc<StructureCatalog>>) {
        self.structure_catalog = catalog;
    }

    /// The structure catalog this manager generates against, if one was
    /// installed. `None` means the builtin master.
    #[inline]
    pub fn structure_catalog(&self) -> Option<&Arc<StructureCatalog>> {
        self.structure_catalog.as_ref()
    }

    /// The cached world spawn column generation plans villages against.
    #[inline]
    pub fn village_spawn_column(&self) -> Option<(i32, i32)> {
        self.village_spawn_column
    }

    pub fn insert_chunk_for_test(&mut self, pos: ChunkPos, chunk: Chunk) {
        self.chunks.insert(pos, Arc::new(chunk));
    }

    #[inline]
    pub fn seed(&self) -> u32 {
        self.world_seed
    }

    #[inline]
    pub fn chunk_edits(&self) -> &ChunkEditMap {
        &self.chunk_edits
    }

    #[inline]
    pub fn has_unsaved_changes(&self) -> bool {
        self.unsaved_changes
    }

    #[inline]
    pub fn mark_saved(&mut self) {
        self.unsaved_changes = false;
    }

    /// Marks the world as having unsaved changes.
    ///
    /// Chest-content edits live in the session-owned chest map rather than
    /// the chunk-edit map, so the chest command path needs the same dirty flag
    /// a block edit sets. This mutates only the flag; the caller decides when
    /// the record was actually changed.
    #[inline]
    pub fn mark_unsaved(&mut self) {
        self.unsaved_changes = true;
    }

    pub fn dirty_mesh_queue_len(&self) -> usize {
        self.dirty_mesh_queue.len()
    }

    pub fn queue_all_loaded_for_test(&mut self) {
        let keys: Vec<ChunkPos> = self.chunks.keys().copied().collect();
        for pos in keys {
            if self.has_all_face_neighbors(pos) {
                self.dirty_mesh_queue.insert(pos);
            }
        }
    }

    #[inline]
    pub fn loaded_chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Season the resident chunk contents were generated under. Advances only
    /// when a rollover wave drains; diagnostics and tests read it to prove a
    /// wave actually completed.
    #[inline]
    pub fn generation_season(&self) -> Season {
        self.generation_season
    }

    /// True while `pos` has resident block data. The rollover contract is that
    /// a resident position is never removed first, so this stays true across a
    /// seasonal swap (no Air gap for physics or edits).
    #[inline]
    pub fn is_resident(&self, pos: ChunkPos) -> bool {
        self.chunks.contains_key(&pos)
    }

    #[inline]
    pub fn render_distance(&self) -> i32 {
        self.render_distance
    }

    pub fn set_render_distance(&mut self, rd: i32) {
        let clamped = rd.clamp(
            crate::settings::RENDER_DISTANCE_MIN,
            crate::settings::RENDER_DISTANCE_MAX,
        );
        if clamped != self.render_distance {
            self.render_distance = clamped;
            self.spiral_offsets = build_spiral_offsets(clamped);
            self.last_center = None;
        }
    }

    #[inline]
    pub fn get_block(&self, wx: i32, wy: i32, wz: i32) -> BlockId {
        if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
            return BlockId::Bedrock;
        }
        if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
            return BlockId::Air;
        }
        let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
        match self.chunks.get(&cpos) {
            Some(chunk) => chunk.get(lx, ly, lz),
            None => BlockId::Air,
        }
    }

    pub fn has_all_face_neighbors(&self, pos: ChunkPos) -> bool {
        for (dx, dy, dz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            let ny = pos.y + dy;
            if !(MIN_CHUNK_Y..=MAX_CHUNK_Y).contains(&ny) {
                continue;
            }
            let npos = ChunkPos::new(pos.x + dx, ny, pos.z + dz);
            if !self.chunks.contains_key(&npos) {
                return false;
            }
        }
        true
    }

    /// True when every chunk of `(cx, cz)` across the full loaded Y range is
    /// resident. Sky-light propagation is column-granular: a partial column
    /// cannot produce a trustworthy grid.
    fn column_is_complete(&self, cx: i32, cz: i32) -> bool {
        (MIN_CHUNK_Y..=MAX_CHUNK_Y).all(|cy| self.chunks.contains_key(&ChunkPos::new(cx, cy, cz)))
    }

    /// True when every chunk of `(cx, cz)` has a sky-light grid. Grids are only
    /// stored for complete columns, so this is also the mesh-readiness signal.
    pub fn has_column_light(&self, cx: i32, cz: i32) -> bool {
        (MIN_CHUNK_Y..=MAX_CHUNK_Y)
            .all(|cy| self.light_grids.contains_key(&ChunkPos::new(cx, cy, cz)))
    }

    /// Meshing reads light from the 3x3 column neighborhood around a chunk
    /// (6 face halos plus the 12 edge strips), so all nine columns must be lit
    /// before a mesh may be baked.
    fn has_light_neighborhood(&self, cx: i32, cz: i32) -> bool {
        (-1..=1).all(|dx| (-1..=1).all(|dz| self.has_column_light(cx + dx, cz + dz)))
    }

    /// Sky light at a world position, used for the padded snapshot's 12 edge
    /// strips.
    ///
    /// Missing grids fall back to full sky light. That fallback is only
    /// reachable for direct `build_padded_chunk` callers (headless edit tests)
    /// before light is seeded: the streaming path refuses to mesh until the 3x3
    /// light neighborhood is ready.
    pub fn light_at_world(&self, wx: i32, wy: i32, wz: i32) -> u8 {
        if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
            return 0;
        }
        if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
            return light::MAX_SKY_LIGHT;
        }
        let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
        self.light_grids
            .get(&cpos)
            .map_or(light::MAX_SKY_LIGHT, |grid| grid.get(lx, ly, lz))
    }

    /// Compute sky light for the inclusive chunk-column region with the same
    /// out-of-range semantics as `get_block`.
    fn compute_light_region(
        &self,
        cx0: i32,
        cx1: i32,
        cz0: i32,
        cz1: i32,
    ) -> FxHashMap<ChunkPos, LightGrid> {
        let chunks = &self.chunks;
        light::compute_region_light(
            |wx, wy, wz| {
                if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 {
                    return BlockId::Bedrock;
                }
                if wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
                    return BlockId::Air;
                }
                let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
                chunks
                    .get(&cpos)
                    .map_or(BlockId::Air, |chunk| chunk.get(lx, ly, lz))
            },
            cx0,
            cx1,
            cz0,
            cz1,
        )
    }

    /// Store freshly computed grids, dirtying already-meshed chunks whose light
    /// actually changed, then re-evaluate mesh readiness for the neighborhood.
    ///
    /// Returns every chunk whose packed grid changed (whether or not it was
    /// already meshed) so the edit path can merge them into its synchronous
    /// remesh set — the dirty-on-light-diff contract.
    fn apply_light_region(
        &mut self,
        grids: FxHashMap<ChunkPos, LightGrid>,
        cx0: i32,
        cx1: i32,
        cz0: i32,
        cz1: i32,
    ) -> Vec<ChunkPos> {
        let mut changed_any = false;
        let mut changed_positions = Vec::new();
        for (pos, grid) in grids {
            // A 3x3 region around a completing column also contains columns
            // that are still loading; their absent chunks read as air and
            // would produce an over-lit grid. Do not store a grid until the
            // column itself is complete -- its own completion recomputes it.
            if !self.column_is_complete(pos.x, pos.z) {
                continue;
            }
            let changed = match self.light_grids.get(&pos) {
                Some(existing) => light::grids_differ(existing, &grid),
                None => true,
            };
            if !changed {
                continue;
            }
            self.light_grids.insert(pos, Arc::new(grid));
            changed_any = true;
            changed_positions.push(pos);
            if self.meshed_chunks.contains(&pos) || self.pending_mesh.contains(&pos) {
                // Dirty-on-light-diff: any mesh baked from the old grid (or an
                // in-flight job carrying one) is stale. Cancelling the pending
                // job makes the drain discard its late result, exactly like the
                // synchronous edit path does.
                self.pending_mesh.remove(&pos);
                self.dirty_mesh_queue.insert(pos);
            }
        }
        if changed_any {
            // Light-readiness can flip for chunks in columns adjacent to the
            // freshly lit region.
            self.queue_light_ready_chunks(cx0 - 1, cx1 + 1, cz0 - 1, cz1 + 1);
        }
        changed_positions
    }

    /// Edit-path light recompute: the 3x3 column ring around the edited chunk.
    ///
    /// Sufficiency proof: a one-block edit's light delta propagates at most 15
    /// blocks laterally (one level lost per BFS step), and 15 < 32 = one chunk
    /// column, so it cannot escape the edited chunk-column +/-1 ring. The whole
    /// 192-block column is recomputed, so there is no vertical escape either.
    ///
    /// Returns the chunks whose packed grid actually changed; callers remesh
    /// them even when they are not voxel-adjacent to the edit.
    fn recompute_light_region_for_edit(&mut self, cx: i32, cz: i32) -> Vec<ChunkPos> {
        let (cx0, cx1, cz0, cz1) = (cx - 1, cx + 1, cz - 1, cz + 1);
        let grids = self.compute_light_region(cx0, cx1, cz0, cz1);
        self.apply_light_region(grids, cx0, cx1, cz0, cz1)
    }

    /// Queue resident, unmeshed chunks whose face and light neighborhoods are
    /// both ready. The 3x3 gate is the mesh-readiness contract from D045.
    fn queue_light_ready_chunks(&mut self, cx0: i32, cx1: i32, cz0: i32, cz1: i32) {
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if !self.has_light_neighborhood(cx, cz) {
                    continue;
                }
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(cx, cy, cz);
                    if self.chunks.contains_key(&pos)
                        && !self.meshed_chunks.contains(&pos)
                        && !self.pending_mesh.contains(&pos)
                        && self.has_all_face_neighbors(pos)
                    {
                        self.dirty_mesh_queue.insert(pos);
                    }
                }
            }
        }
    }

    /// Column-ready trigger: once a column is complete it gains sky light, and
    /// the surrounding 3x3 columns are recomputed so lateral bleed into already
    /// loaded neighbours is captured.
    ///
    /// The frame thread only enqueues here. The actual propagation runs on a
    /// rayon worker and is applied on a later `update_streaming` call, so a
    /// column completing mid-crossing cannot block the frame (MEM229 / D072,
    /// decision decouple-light).
    fn propagate_light_for_completed_column(&mut self, cx: i32, cz: i32) {
        if self.has_column_light(cx, cz) || !self.column_is_complete(cx, cz) {
            return;
        }
        self.enqueue_light_column(cx, cz);
    }

    /// Queue one complete column for off-thread light computation. Deduped
    /// against both the pending queue and in-flight jobs.
    fn enqueue_light_column(&mut self, cx: i32, cz: i32) {
        let key = (cx, cz);
        if self.queued_light.contains(&key) || self.light_inflight.contains(&key) {
            return;
        }
        self.next_light_seq += 1;
        self.pending_light.push_back((cx, cz, self.next_light_seq));
        self.queued_light.insert(key);
    }

    /// Snapshot the 3x3 column neighborhood of up to `LIGHT_DISPATCH_BUDGET`
    /// queued columns and hand each snapshot to rayon. Runs late in
    /// `update_streaming`, so the frame pays only the snapshot clone, never the
    /// light BFS.
    fn dispatch_light_jobs(&mut self) {
        for _ in 0..LIGHT_DISPATCH_BUDGET {
            let Some((cx, cz, seq)) = self.pending_light.pop_front() else {
                break;
            };
            self.queued_light.remove(&(cx, cz));

            // State may have changed while queued: an edit's synchronous
            // recompute can light the column, or an unload can remove it.
            // An incomplete column re-enqueues itself when it completes.
            if self.has_column_light(cx, cz) || !self.column_is_complete(cx, cz) {
                continue;
            }

            let mut chunks: FxHashMap<ChunkPos, Arc<Chunk>> = FxHashMap::default();
            let mut complete_columns: FxHashSet<(i32, i32)> = FxHashSet::default();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let ccx = cx + dx;
                    let ccz = cz + dz;
                    if self.column_is_complete(ccx, ccz) {
                        complete_columns.insert((ccx, ccz));
                    }
                    for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                        let pos = ChunkPos::new(ccx, cy, ccz);
                        if let Some(chunk) = self.chunks.get(&pos) {
                            chunks.insert(pos, Arc::clone(chunk));
                        }
                    }
                }
            }

            let epoch = self.light_epoch;
            let tx = self.light_tx.clone();
            self.light_inflight.insert((cx, cz));
            rayon::spawn(move || {
                let grids = compute_light_region_snapshot(&chunks, cx - 1, cx + 1, cz - 1, cz + 1);
                let _ = tx.send(LightJobResult {
                    trigger: (cx, cz),
                    seq,
                    epoch,
                    grids,
                    complete_columns,
                });
            });
        }
    }

    /// Apply finished light jobs from the frame thread. Bounded per call; a
    /// result that raced an edit (epoch mismatch) or that read a still-loading
    /// neighbourhood (older seq than already applied) is discarded, and any
    /// column left unlit is re-queued so the pipeline cannot strand it.
    fn drain_light_results(&mut self) {
        for _ in 0..LIGHT_RESULT_DRAIN_BUDGET {
            let Ok(result) = self.light_rx.try_recv() else {
                break;
            };
            self.light_inflight.remove(&result.trigger);
            self.apply_light_result(result);
        }
    }

    fn apply_light_result(&mut self, result: LightJobResult) {
        let stale_epoch = result.epoch != self.light_epoch;
        let LightJobResult {
            trigger,
            seq,
            grids,
            complete_columns,
            ..
        } = result;

        if stale_epoch {
            // The edit path already recomputed the columns the edit can reach.
            // Anything else in this job still lacks light and must be redone
            // from a post-edit snapshot.
            for &(cx, cz) in &complete_columns {
                if !self.has_column_light(cx, cz) && self.column_is_complete(cx, cz) {
                    self.enqueue_light_column(cx, cz);
                }
            }
            return;
        }

        let mut accepted: FxHashMap<ChunkPos, LightGrid> = FxHashMap::default();
        for (pos, grid) in grids {
            let column = (pos.x, pos.z);
            // Grids are only trustworthy for columns the worker snapshot saw
            // complete (see `LightJobResult::complete_columns`).
            if !complete_columns.contains(&column) {
                continue;
            }
            // Out-of-order worker completion: a newer request already applied
            // a grid for this column, so an older snapshot must not overwrite
            // it (older snapshots can read missing neighbours as air).
            if let Some(applied) = self.light_applied_seq.get(&column) {
                if seq < *applied {
                    continue;
                }
            }
            accepted.insert(pos, grid);
        }
        for &column in &complete_columns {
            let entry = self.light_applied_seq.entry(column).or_insert(seq);
            if seq > *entry {
                *entry = seq;
            }
        }
        // `apply_light_region` re-checks current completeness and the
        // dirty-on-light-diff contract, exactly like the synchronous path.
        self.apply_light_region(
            accepted,
            trigger.0 - 1,
            trigger.0 + 1,
            trigger.1 - 1,
            trigger.1 + 1,
        );
    }

    /// Test seam: recompute sky light for every resident complete column without
    /// going through rayon streaming. Computes one region spanning all complete
    /// columns plus a one-chunk margin, so every column's light is independent
    /// of the region boundary (max lateral attenuation 15 < 32).
    pub fn recompute_light_for_test(&mut self) {
        let mut complete: Vec<(i32, i32)> = self
            .chunks
            .keys()
            .map(|pos| (pos.x, pos.z))
            .collect::<FxHashSet<_>>()
            .into_iter()
            .filter(|&(cx, cz)| self.column_is_complete(cx, cz))
            .collect();
        if complete.is_empty() {
            return;
        }
        complete.sort_unstable();
        let cx0 = complete.iter().map(|c| c.0).min().unwrap() - 1;
        let cx1 = complete.iter().map(|c| c.0).max().unwrap() + 1;
        let cz0 = complete.iter().map(|c| c.1).min().unwrap() - 1;
        let cz1 = complete.iter().map(|c| c.1).max().unwrap() + 1;
        let grids = self.compute_light_region(cx0, cx1, cz0, cz1);
        self.apply_light_region(grids, cx0, cx1, cz0, cz1);
    }

    /// Build the padded volume for `pos` from a 3x3x3 `Arc` snapshot taken on
    /// the calling (frame) thread.
    ///
    /// The heavy 34^3 assembly is *not* done here: streaming dispatches this
    /// function onto the rayon mesh worker through [`build_padded_from_snapshot`],
    /// so the frame thread only clones map handles (the S08 profile measured
    /// the old frame-thread build at ~63% of dispatch time). Synchronous
    /// callers (`set_block_immediate`, the presentation demo and tests) still
    /// get the same result.
    pub fn build_padded_chunk(&self, pos: ChunkPos) -> Option<PaddedChunk> {
        Some(build_padded_from_snapshot(&self.mesh_snapshot(pos)?))
    }

    /// Snapshot every resident chunk and light grid a mesh job for `pos` may
    /// read, as `Arc` handles.
    ///
    /// Returns `None` under the same early-outs as the old frame-thread build:
    /// the center must be resident and all six in-range face neighbours must be
    /// present. Absent diagonal or vertical-out-of-range entries are simply not
    /// collected; the padded builder reads them as air / full sky light, which
    /// matches `get_block`/`light_at_world`.
    fn mesh_snapshot(&self, pos: ChunkPos) -> Option<MeshSnapshot> {
        self.chunks.get(&pos)?;
        let mut chunks = FxHashMap::default();
        let mut light = FxHashMap::default();
        for dy in -1..=1 {
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let npos = ChunkPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                    if let Some(chunk) = self.chunks.get(&npos) {
                        chunks.insert(npos, Arc::clone(chunk));
                    }
                    if let Some(grid) = self.light_grids.get(&npos) {
                        light.insert(npos, Arc::clone(grid));
                    }
                }
            }
        }
        let snapshot = MeshSnapshot { pos, chunks, light };
        snapshot.has_all_face_neighbors(pos).then_some(snapshot)
    }

    pub fn set_block_immediate(
        &mut self,
        wx: i32,
        wy: i32,
        wz: i32,
        block: BlockId,
    ) -> Vec<(ChunkPos, ChunkMesh)> {
        if wy < MIN_CHUNK_Y * CHUNK_SIZE as i32 || wy >= (MAX_CHUNK_Y + 1) * CHUNK_SIZE as i32 {
            return Vec::new();
        }
        let (cpos, (lx, ly, lz)) = world_to_chunk_and_local(wx, wy, wz);
        let Some(chunk) = self.chunks.get_mut(&cpos) else {
            return Vec::new();
        };
        // Copy-on-write: an in-flight light/mesh job may still hold the old
        // handle, and it must keep reading the pre-edit blocks.
        let chunk = Arc::make_mut(chunk);
        chunk.set(lx, ly, lz, block);
        chunk.try_compress();

        // Any in-flight light job may have snapshotted the pre-edit block. Bump
        // the epoch so its result is discarded instead of overwriting the
        // synchronous recompute below.
        self.light_epoch = self.light_epoch.wrapping_add(1);

        self.chunk_edits
            .insert_block(cpos, linear_index(lx, ly, lz) as u16, block);
        self.unsaved_changes = true;

        // A block edit changes sky light. Recompute the edit's chunk-column
        // +/-1 ring (the provably sufficient region: max lateral attenuation
        // 15 < one 32-block chunk, full 192-block height). Chunks whose light
        // grid changed must be remeshed even when the edit is not at their
        // voxel boundary. Skip while the edited column is still loading: the
        // column-ready trigger will recompute it once it is complete, and a
        // region computed with absent chunks would be over-lit.
        let light_dirty = if self.column_is_complete(cpos.x, cpos.z) {
            self.recompute_light_region_for_edit(cpos.x, cpos.z)
        } else {
            Vec::new()
        };

        let mut dirty = vec![cpos];
        let last = CHUNK_SIZE - 1;
        if lx == 0 {
            dirty.push(ChunkPos::new(cpos.x - 1, cpos.y, cpos.z));
        } else if lx == last {
            dirty.push(ChunkPos::new(cpos.x + 1, cpos.y, cpos.z));
        }
        if ly == 0 && cpos.y > MIN_CHUNK_Y {
            dirty.push(ChunkPos::new(cpos.x, cpos.y - 1, cpos.z));
        } else if ly == last && cpos.y < MAX_CHUNK_Y {
            dirty.push(ChunkPos::new(cpos.x, cpos.y + 1, cpos.z));
        }
        if lz == 0 {
            dirty.push(ChunkPos::new(cpos.x, cpos.y, cpos.z - 1));
        } else if lz == last {
            dirty.push(ChunkPos::new(cpos.x, cpos.y, cpos.z + 1));
        }
        for pos in light_dirty {
            if !dirty.contains(&pos) {
                dirty.push(pos);
            }
        }

        let mut out = Vec::with_capacity(dirty.len());
        for dpos in dirty {
            self.pending_mesh.remove(&dpos);
            if let Some(padded) = self.build_padded_chunk(dpos) {
                let mesh = mesh_chunk_with(&padded, &self.block_faces);
                self.meshed_chunks.insert(dpos);
                self.dirty_mesh_queue.remove(&dpos);
                out.push((dpos, mesh));
            }
        }
        out
    }

    /// The season newly generated chunks must use: the target of an in-flight
    /// rollover, or the settled generation season at rest.
    ///
    /// A chunk that loads while a wave is in flight must land already in the
    /// target season. Otherwise it would be silently stale: the wave snapshot
    /// predates it (so it is never queued) and `generation_season` advances
    /// when the queue drains.
    fn current_gen_season(&self) -> Season {
        self.season_rollover_target
            .unwrap_or(self.generation_season)
    }

    /// Start one rollover wave when the requested season differs from the one
    /// the resident content was generated under.
    ///
    /// Nothing is dropped from `self.chunks`: the wave replaces chunks in place
    /// through the normal generation queue. While a wave is in flight a second
    /// season change is ignored; once it drains, the next call sees the new
    /// mismatch and starts another wave (so a fast calendar costs bounded
    /// waves, never a one-frame full-world remesh).
    fn begin_season_rollover_if_needed(&mut self, center_chunk: ChunkPos, season: Season) {
        if season == self.generation_season || self.season_rollover_target.is_some() {
            return;
        }
        let mut positions: Vec<ChunkPos> = self.chunks.keys().copied().collect();
        // `dirty_mesh_queue` is an unordered set, so the wave cannot inherit an
        // order from it: sort explicitly, nearest-first by the same dist² key
        // the mesh dispatch uses (x/z only, so a whole column travels
        // together), with a total-order tie-break for reproducibility.
        positions.sort_by_key(|pos| {
            let dx = pos.x - center_chunk.x;
            let dz = pos.z - center_chunk.z;
            (dx * dx + dz * dz, pos.x, pos.z, pos.y)
        });
        self.season_rollover = positions.into();
        self.season_rollover_target = Some(season);
    }

    /// Dispatch up to [`SEASON_ROLLOVER_BUDGET`] seasonal replacements per
    /// frame through the existing `gen_tx`/`pending_gen` machinery, so their
    /// results ride the ordinary generation drain and never a separate path.
    fn dispatch_season_rollover(&mut self) {
        let Some(target) = self.season_rollover_target else {
            return;
        };
        let seed = self.world_seed;
        let mut dispatched = 0usize;
        while dispatched < SEASON_ROLLOVER_BUDGET && self.pending_gen.len() < PENDING_GEN_CAP {
            let Some(pos) = self.season_rollover.pop_front() else {
                break;
            };
            // Unloaded since the snapshot, or already covered by a player-
            // driven generation dispatch: never double-track a position. A
            // dropped position is harmless either way -- if it reloads it is
            // generated in the target season via `current_gen_season`.
            if !self.chunks.contains_key(&pos) || self.pending_gen.contains(&pos) {
                continue;
            }
            self.pending_gen.insert(pos);
            self.season_rollover_inflight.insert(pos);
            let tx = self.gen_tx.clone();
            // The seasonal replacement must use the same pack rules and the
            // same village catalog as the first generation, or winter would
            // silently erase authored ore and every village.
            let rules = Arc::clone(&self.worldgen_rules);
            let catalog = self.village_catalog.clone();
            let structures = self.structure_catalog.clone();
            let spawn = self.village_spawn_column;
            rayon::spawn(move || {
                let chunk = generate_chunk_with_context(
                    pos,
                    seed,
                    target,
                    &gen_context(
                        rules.as_ref(),
                        catalog.as_deref(),
                        spawn,
                        structures.as_deref(),
                    ),
                );
                let _ = tx.send((pos, chunk));
            });
            dispatched += 1;
        }
        if self.season_rollover.is_empty() {
            // The queue has drained: resident content is now (or is arriving
            // as) the target season, and the settle point is where staleness
            // keying moves. Steady-state streaming then resumes unchanged: a
            // stable season never re-enters this path.
            self.generation_season = target;
            self.season_rollover_target = None;
        }
    }

    /// Replace a resident chunk with its seasonal regeneration, in place.
    ///
    /// The old chunk is overwritten rather than removed first, so a resident
    /// position never reads as Air: `get_block` cannot drop the player through
    /// the floor, `set_block_immediate` cannot silently no-op on a missing
    /// chunk, and the GPU keeps drawing the old mesh until the new one lands.
    /// The caller has already re-applied `chunk_edits`, so edits always win:
    /// mined blocks stay mined while the surroundings turn white.
    fn swap_resident_chunk(&mut self, pos: ChunkPos, chunk: Chunk) {
        self.chunks.insert(pos, Arc::new(chunk));

        // Sky light is derived from these blocks. Drop the whole (x, z)
        // column BEFORE asking for light: `propagate_light_for_completed_column`
        // early-returns while `has_column_light` is true, so dropping afterwards
        // would leave the wave permanently unlit.
        for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
            self.light_grids.remove(&ChunkPos::new(pos.x, cy, pos.z));
        }
        if self.column_is_complete(pos.x, pos.z) {
            self.force_enqueue_light_column(pos.x, pos.z);
        }
        // An incomplete column has no grids to drop and re-lights itself when
        // it completes via the column-ready trigger.

        // The old mesh is stale; drop it and let the wave re-mesh once the
        // column's fresh light lands (the dispatch gate checks the 3x3 light
        // neighborhood). The global `light_epoch` is deliberately NOT bumped:
        // that would discard the whole in-flight light pipeline, while the
        // per-column sequence guard is already sufficient.
        self.pending_mesh.remove(&pos);
        self.meshed_chunks.remove(&pos);
        self.dirty_mesh_queue.insert(pos);
    }

    /// Enqueue a fresh light job for one column even when an older job is still
    /// in flight, and floor `light_applied_seq` at the fresh sequence so the
    /// older snapshot can never win on arrival.
    ///
    /// The edit path can afford the global `light_epoch` bump because it
    /// recomputes synchronously. The rollover must stay inside the per-frame
    /// light budgets, so it relies on the per-column sequence instead -- the
    /// same guard that already resolves out-of-order worker completion. The
    /// floor is the fresh sequence itself, so the fresh result (equal, not
    /// older) is still accepted.
    fn force_enqueue_light_column(&mut self, cx: i32, cz: i32) {
        self.next_light_seq += 1;
        let seq = self.next_light_seq;
        self.light_applied_seq.insert((cx, cz), seq);
        self.pending_light.push_back((cx, cz, seq));
        self.queued_light.insert((cx, cz));
    }

    pub fn update_streaming(
        &mut self,
        center_chunk: ChunkPos,
        season: Season,
    ) -> (Vec<(ChunkPos, ChunkMesh)>, Vec<ChunkPos>) {
        let mut completed_meshes = Vec::new();
        let mut unloaded = Vec::new();

        // 0. Season staleness: a requested season that differs from the one the
        //    resident content was generated under starts one bounded rollover
        //    wave. Nothing is dropped; replacements ride the normal gen queue.
        self.begin_season_rollover_if_needed(center_chunk, season);

        // 1. Drain up to 48 generated chunks per frame
        for _ in 0..48 {
            let Ok((pos, mut chunk)) = self.gen_rx.try_recv() else {
                break;
            };
            self.pending_gen.remove(&pos);
            // Only a rollover dispatch targets an already-resident position;
            // track its own in-flight set so a first load can never be
            // mistaken for a replacement (and vice versa).
            let replacement =
                self.season_rollover_inflight.remove(&pos) && self.chunks.contains_key(&pos);
            if let Some(edits) = self.chunk_edits.get(&pos) {
                // Edits are applied to every generation result: they always win
                // over the season.
                for (&idx, &block) in edits {
                    chunk.set_by_index(idx, block);
                }
                chunk.try_compress();
            }
            if replacement {
                self.swap_resident_chunk(pos, chunk);
            } else {
                self.chunks.insert(pos, Arc::new(chunk));

                // Column-ready trigger: this chunk may be the last piece of a
                // full 192-block column. Only enqueue here; the light BFS runs
                // on a rayon worker and lands on a later frame.
                self.propagate_light_for_completed_column(pos.x, pos.z);
            }

            // Check if this chunk and its 6 neighbors can now be queued for meshing
            for (dx, dy, dz) in [
                (0, 0, 0),
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ] {
                let npos = ChunkPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                if npos.y >= MIN_CHUNK_Y
                    && npos.y <= MAX_CHUNK_Y
                    && !self.meshed_chunks.contains(&npos)
                    && !self.pending_mesh.contains(&npos)
                    && self.chunks.contains_key(&npos)
                    && self.has_all_face_neighbors(npos)
                    && self.has_light_neighborhood(npos.x, npos.z)
                {
                    self.dirty_mesh_queue.insert(npos);
                }
            }
        }

        // 2. Apply up to 8 finished light jobs. Grids were computed on rayon;
        //    this step only inserts them and re-evaluates mesh readiness.
        self.drain_light_results();

        // 3. Drain up to 32 completed meshes per frame
        for _ in 0..MESH_DRAIN_BUDGET {
            let Ok((pos, mesh)) = self.mesh_rx.try_recv() else {
                break;
            };
            if self.pending_mesh.remove(&pos) && self.chunks.contains_key(&pos) {
                self.meshed_chunks.insert(pos);
                // `None` is the worker's "no solid or liquid cells" outcome,
                // matching the old frame-thread skip: mark meshed, no upload.
                if let Some(mesh) = mesh {
                    completed_meshes.push((pos, mesh));
                }
            }
        }

        // 4. Unload chunks far outside render_distance + 2 when player moves to a new chunk
        let center_2d = ChunkPos::new(center_chunk.x, 0, center_chunk.z);
        if self.last_center != Some(center_2d) {
            self.last_center = Some(center_2d);
            let unload_r = self.render_distance + 2;
            let unload_r2 = unload_r * unload_r + 2;

            self.chunks.retain(|&pos, _| {
                let dx = pos.x - center_chunk.x;
                let dz = pos.z - center_chunk.z;
                let keep = dx * dx + dz * dz <= unload_r2;
                if !keep {
                    self.meshed_chunks.remove(&pos);
                    self.dirty_mesh_queue.remove(&pos);
                    unloaded.push(pos);
                }
                keep
            });

            // Light is derived data: drop it with the chunks and let the
            // column-ready trigger recompute on reload. Residual staleness in a
            // still-loaded neighbour (its light was fed by an unloaded column)
            // is invisible: unloads happen beyond render_distance + 2 while
            // meshes only exist within render_distance, so every meshed chunk
            // keeps its full halo ring resident.
            self.light_grids.retain(|&pos, _| {
                let dx = pos.x - center_chunk.x;
                let dz = pos.z - center_chunk.z;
                dx * dx + dz * dz <= unload_r2
            });
            // Drop queued/applied light bookkeeping for unloaded columns. Jobs
            // already running finish and are skipped on arrival because their
            // columns are no longer complete.
            self.pending_light.retain(|&(cx, cz, _)| {
                let dx = cx - center_chunk.x;
                let dz = cz - center_chunk.z;
                dx * dx + dz * dz <= unload_r2
            });
            self.queued_light.retain(|&(cx, cz)| {
                let dx = cx - center_chunk.x;
                let dz = cz - center_chunk.z;
                dx * dx + dz * dz <= unload_r2
            });
            self.light_applied_seq.retain(|&(cx, cz), _| {
                let dx = cx - center_chunk.x;
                let dz = cz - center_chunk.z;
                dx * dx + dz * dz <= unload_r2
            });
            // Positions that left the world during a wave are dropped from the
            // queue: if they ever reload they are generated in the target
            // season through `current_gen_season`.
            self.season_rollover.retain(|&pos| {
                let dx = pos.x - center_chunk.x;
                let dz = pos.z - center_chunk.z;
                dx * dx + dz * dz <= unload_r2
            });
        }

        // 5. Seasonal rollover wave: replace at most SEASON_ROLLOVER_BUDGET
        //    resident chunks per frame through the same generation queue, ahead
        //    of new chunk loads so a wave is never starved by a crossing.
        self.dispatch_season_rollover();

        // 6. Dispatch new terrain generation tasks in spiral order around center_chunk
        let mut dispatched_gen = 0;
        let seed = self.world_seed;
        // Chunks generated while a wave is in flight must land in the target
        // season, or they would be stale the moment the wave drains.
        let gen_season = self.current_gen_season();
        // Same context as the rollover dispatch: the rules and catalog are
        // cloned once for the loop and once more per job (each job owns its
        // inputs). A world that never installed a catalog simply carries
        // `None` and an empty rule slice, matching the legacy seam.
        let rules = Arc::clone(&self.worldgen_rules);
        let catalog = self.village_catalog.clone();
        let structures = self.structure_catalog.clone();
        let spawn = self.village_spawn_column;
        'spiral: for &(dx, dz) in &self.spiral_offsets {
            if self.pending_gen.len() >= PENDING_GEN_CAP || dispatched_gen >= 32 {
                break;
            }
            let cx = center_chunk.x + dx;
            let cz = center_chunk.z + dz;
            for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                let pos = ChunkPos::new(cx, cy, cz);
                if !self.chunks.contains_key(&pos) && !self.pending_gen.contains(&pos) {
                    self.pending_gen.insert(pos);
                    let tx = self.gen_tx.clone();
                    let rules = Arc::clone(&rules);
                    let catalog = catalog.clone();
                    let structures = structures.clone();
                    rayon::spawn(move || {
                        let chunk = generate_chunk_with_context(
                            pos,
                            seed,
                            gen_season,
                            &gen_context(
                                rules.as_ref(),
                                catalog.as_deref(),
                                spawn,
                                structures.as_deref(),
                            ),
                        );
                        let _ = tx.send((pos, chunk));
                    });
                    dispatched_gen += 1;
                    if dispatched_gen >= 32 {
                        break 'spiral;
                    }
                }
            }
        }

        // 7. Fast-clear any Uniform(Air) chunks from dirty_mesh_queue before counting the 24-chunk frame budget
        let mut empty_air_chunks = Vec::new();
        for &pos in &self.dirty_mesh_queue {
            if self.chunks.get(&pos).and_then(|c| c.is_uniform()) == Some(BlockId::Air) {
                empty_air_chunks.push(pos);
            }
        }
        for pos in empty_air_chunks {
            self.dirty_mesh_queue.remove(&pos);
            self.meshed_chunks.insert(pos);
        }

        // Dispatch meshing tasks for chunks inside render_distance whose 6 neighbors are ready
        let rd2 = self.render_distance * self.render_distance;
        let mut ready_to_mesh: Vec<ChunkPos> = self
            .dirty_mesh_queue
            .iter()
            .copied()
            .filter(|pos| {
                if !self.has_light_neighborhood(pos.x, pos.z) {
                    return false;
                }
                let dx = pos.x - center_chunk.x;
                let dz = pos.z - center_chunk.z;
                dx * dx + dz * dz <= rd2
            })
            .collect();

        // Sort closest to player first so nearby terrain appears immediately
        ready_to_mesh.sort_by_key(|pos| {
            let dx = pos.x - center_chunk.x;
            let dz = pos.z - center_chunk.z;
            dx * dx + dz * dz
        });

        for pos in ready_to_mesh.into_iter().take(24) {
            if self.pending_mesh.len() >= 64 {
                break;
            }
            self.dirty_mesh_queue.remove(&pos);
            // Clone the handle set on the frame thread, then do all heavy work
            // on rayon (MEM243/D072). `None` is the same early-out the old
            // synchronous build had: not ready to mesh yet.
            let Some(snapshot) = self.mesh_snapshot(pos) else {
                continue;
            };
            self.pending_mesh.insert(pos);
            let tx = self.mesh_tx.clone();
            // Clone the shared table before the `move` closure: the worker
            // owns a pointer, not a borrow of the manager.
            let faces = Arc::clone(&self.block_faces);
            rayon::spawn(move || {
                let padded = build_padded_from_snapshot(&snapshot);
                // Every non-Air cell (solid, water, glass, cross plants) is
                // renderable geometry; only a fully empty volume skips.
                let mesh = if !padded.has_any_render {
                    None
                } else {
                    Some(mesh_chunk_with(&padded, &faces))
                };
                let _ = tx.send((pos, mesh));
            });
        }

        // 8. Hand queued columns to rayon last, so snapshotting (up to 54
        //    `Arc` handle clones, not block-array copies) never delays this
        //    frame's mesh dispatch. Both the 34^3 padded assembly and the
        //    greedy mesh run on rayon; the frame thread only snapshots and
        //    dispatches (MEM243/D072). Worker results are applied by step 2 of
        //    a later frame.
        self.dispatch_light_jobs();

        (completed_meshes, unloaded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::block::BlockId;
    use crate::world::prefab::WORLDGEN_DIR;
    use crate::world::terrain::{find_spawn_column, generate_chunk_seeded};
    use crate::world::village::{village_plan_with_spawn, VillageCell, VillagePlan};
    use std::path::Path;

    /// Serialises the tests that depend on the shared global rayon pool. The
    /// ocean-crossing acceptance test deliberately saturates that pool (a full
    /// rd=4 ring of debug-mode light jobs), and the streaming tests below prove
    /// worker results land inside bounded retry windows. Holding this lock keeps
    /// those windows meaningful instead of racing a load-generating sibling.
    static HEAVY_STREAMING_POOL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Acquire the heavy-streaming lock, ignoring poisoning: a panic in a
    /// sibling test is reported by that test, not by every later tenant.
    fn lock_heavy_streaming() -> std::sync::MutexGuard<'static, ()> {
        HEAVY_STREAMING_POOL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn test_boundary_block_edit_marks_neighbor_dirty() {
        let mut mgr = WorldManager::new(2);
        mgr.insert_chunk_for_test(ChunkPos::new(0, 0, 0), Chunk::new_uniform(BlockId::Stone));
        mgr.insert_chunk_for_test(ChunkPos::new(-1, 0, 0), Chunk::new_uniform(BlockId::Stone));
        for dir in [
            ChunkPos::new(1, 0, 0),
            ChunkPos::new(0, 1, 0),
            ChunkPos::new(0, -1, 0),
            ChunkPos::new(0, 0, 1),
            ChunkPos::new(0, 0, -1),
            ChunkPos::new(-2, 0, 0),
            ChunkPos::new(-1, 1, 0),
            ChunkPos::new(-1, -1, 0),
            ChunkPos::new(-1, 0, 1),
            ChunkPos::new(-1, 0, -1),
        ] {
            mgr.insert_chunk_for_test(dir, Chunk::new_uniform(BlockId::Air));
        }

        // Breaking block at wx = 0 (local x = 0 of chunk 0,0,0) borders chunk (-1,0,0) at local x = 31
        let remeshed = mgr.set_block_immediate(0, 5, 5, BlockId::Air);
        let positions: Vec<ChunkPos> = remeshed.iter().map(|(p, _)| *p).collect();
        assert!(positions.contains(&ChunkPos::new(0, 0, 0)));
        assert!(positions.contains(&ChunkPos::new(-1, 0, 0)));
    }

    #[test]
    fn test_set_block_immediate_cancels_inflight_pending_mesh() {
        let mut mgr = WorldManager::new(4);
        let cpos = ChunkPos::new(0, 0, 0);
        mgr.insert_chunk_for_test(cpos, Chunk::new_uniform(BlockId::Stone));
        for dir in [
            ChunkPos::new(1, 0, 0),
            ChunkPos::new(-1, 0, 0),
            ChunkPos::new(0, 1, 0),
            ChunkPos::new(0, -1, 0),
            ChunkPos::new(0, 0, 1),
            ChunkPos::new(0, 0, -1),
        ] {
            mgr.insert_chunk_for_test(dir, Chunk::new_uniform(BlockId::Air));
        }

        // Simulate an older in-flight background mesh that completes after a synchronous block edit
        mgr.pending_mesh.insert(cpos);
        let _ = mgr.mesh_tx.send((cpos, Some(ChunkMesh::new())));

        let remeshed = mgr.set_block_immediate(5, 5, 5, BlockId::Air);
        assert_eq!(remeshed.len(), 1);

        // Subsequent streaming update must discard the stale in-flight mesh result
        let (completed, _) = mgr.update_streaming(cpos, Season::Summer);
        assert!(
            !completed.iter().any(|(p, _)| *p == cpos),
            "stale in-flight mesh must be ignored after set_block_immediate"
        );
    }

    #[test]
    fn arc_snapshot_is_isolated_from_later_edits() {
        let mut mgr = WorldManager::new(4);
        let cpos = ChunkPos::new(0, 0, 0);
        mgr.insert_chunk_for_test(cpos, Chunk::new_uniform(BlockId::Stone));
        for dir in [
            ChunkPos::new(1, 0, 0),
            ChunkPos::new(-1, 0, 0),
            ChunkPos::new(0, 1, 0),
            ChunkPos::new(0, -1, 0),
            ChunkPos::new(0, 0, 1),
            ChunkPos::new(0, 0, -1),
        ] {
            mgr.insert_chunk_for_test(dir, Chunk::new_uniform(BlockId::Air));
        }

        // Stand in for an in-flight mesh/light job: keep the handle it would
        // have snapshotted before the edit.
        let snapshot = Arc::clone(mgr.chunks.get(&cpos).expect("center is resident"));
        let _ = mgr.set_block_immediate(5, 5, 5, BlockId::Air);

        assert_eq!(snapshot.get(5, 5, 5), BlockId::Stone);
        assert_eq!(
            mgr.chunks
                .get(&cpos)
                .expect("center stays resident")
                .get(5, 5, 5),
            BlockId::Air
        );
    }

    #[test]
    fn padded_snapshot_matches_world_accessors() {
        use crate::mesh::greedy::{padded_index, PADDED_SIZE};

        let mut mgr = WorldManager::new(4);
        // Full 3x3 column ring across the whole loaded Y range: exactly the
        // window the padded builder reads (face halos plus the 12 edge strips).
        for dx in -1..=1 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    mgr.insert_chunk_for_test(
                        pos,
                        generate_chunk_seeded(pos, 1337, Season::Summer),
                    );
                }
            }
        }
        mgr.recompute_light_for_test();

        // Bottom, middle and top centers exercise the bedrock floor, ordinary
        // interior halos and the open-sky ceiling. `is_solid()` is false only
        // for Air and Water, so the raw-id comparison below is exact.
        for center in [
            ChunkPos::new(0, MIN_CHUNK_Y, 0),
            ChunkPos::new(0, 0, 0),
            ChunkPos::new(0, MAX_CHUNK_Y, 0),
        ] {
            let padded = mgr
                .build_padded_chunk(center)
                .expect("full halo ring is resident and lit");
            let base_wx = center.x * CHUNK_SIZE as i32;
            let base_wy = center.y * CHUNK_SIZE as i32;
            let base_wz = center.z * CHUNK_SIZE as i32;
            for py in 0..PADDED_SIZE {
                for pz in 0..PADDED_SIZE {
                    for px in 0..PADDED_SIZE {
                        let wx = base_wx + px as i32 - 1;
                        let wy = base_wy + py as i32 - 1;
                        let wz = base_wz + pz as i32 - 1;
                        let idx = padded_index(px, py, pz);
                        assert_eq!(
                            padded.voxels[idx],
                            mgr.get_block(wx, wy, wz).to_raw(),
                            "voxel mismatch at padded ({px},{py},{pz}) for {center:?}"
                        );
                        assert_eq!(
                            padded.light[idx],
                            mgr.light_at_world(wx, wy, wz),
                            "light mismatch at padded ({px},{py},{pz}) for {center:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_chunk_edits_persist_across_unload_and_regeneration() {
        let _heavy = lock_heavy_streaming();
        let mut mgr = WorldManager::with_seed_and_edits(4, 1337, ChunkEditMap::default());
        let c0 = ChunkPos::new(0, 1, 0);
        let c_neg_x = ChunkPos::new(-1, 1, 0);
        for dx in -2..=1 {
            for dy in 0..=2 {
                for dz in -1..=1 {
                    let p = ChunkPos::new(dx, dy, dz);
                    mgr.insert_chunk_for_test(p, generate_chunk_seeded(p, 1337, Season::Summer));
                }
            }
        }

        // Place a Brick block at wx = 0, wy = 40, wz = 5 (local x = 0 of chunk (0, 1, 0))
        mgr.set_block_immediate(0, 40, 5, BlockId::Brick);
        assert!(mgr.has_unsaved_changes());
        assert_eq!(mgr.get_block(0, 40, 5), BlockId::Brick);

        // Move player far away (chunk 100, 1, 100) to force unloading chunk (0, 1, 0)
        let (_, unloaded) = mgr.update_streaming(ChunkPos::new(100, 1, 100), Season::Summer);
        assert!(unloaded.contains(&c0));
        assert_eq!(mgr.get_block(0, 40, 5), BlockId::Air);

        // Move back to (0, 1, 0) and pump streaming until (0, 1, 0) regenerates.
        // The pump is deadline-based because the debug lib suite runs ~600 tests
        // in parallel and the shared rayon pool can take far longer than the
        // isolated round-trip; the iteration cap keeps it finite if a real
        // regression ever stops the chunk from arriving.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut pump = 0usize;
        while mgr.get_block(0, 40, 5) != BlockId::Brick
            && pump < 10_000
            && std::time::Instant::now() < deadline
        {
            mgr.update_streaming(c0, Season::Summer);
            pump += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            mgr.get_block(0, 40, 5),
            BlockId::Brick,
            "the edited chunk must regenerate with its edit applied inside the bounded pump \
             window ({pump} polls)"
        );
        let _ = c_neg_x;
    }

    /// A wheat stage is an ordinary chunk edit, so a forced unload and
    /// regeneration must reapply it exactly like any other player edit. The
    /// pump uses the same bounded `update_streaming` pattern as the brick test,
    /// but pins a real before/after unload so the test cannot pass vacuously.
    #[test]
    fn wheat_edit_survives_forced_unload_and_regeneration() {
        let _heavy = lock_heavy_streaming();
        let seed = 1337;
        let origin = ChunkPos::new(0, 0, 0);
        let (lx, ly, lz) = (5usize, 10usize, 5usize);
        let mut edits = ChunkEditMap::default();
        edits.insert_block(
            origin,
            linear_index(lx, ly, lz) as u16,
            BlockId::WheatStage1,
        );
        let (wx, wy, wz) = (lx as i32, ly as i32, lz as i32);

        let mut mgr = WorldManager::with_seed_and_edits(4, seed, edits.clone());

        // Warm the origin chunk in until the persisted stage is live.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        while mgr.get_block(wx, wy, wz) != BlockId::WheatStage1
            && std::time::Instant::now() < deadline
        {
            mgr.update_streaming(origin, Season::Summer);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            mgr.get_block(wx, wy, wz),
            BlockId::WheatStage1,
            "the persisted stage never loaded"
        );
        assert!(
            mgr.is_resident(origin),
            "the warm pump must make the origin chunk resident"
        );

        // Force a real unload by moving far outside the unload radius.
        let far = ChunkPos::new(1000, 0, 1000);
        let (_, unloaded) = mgr.update_streaming(far, Season::Summer);
        assert!(
            unloaded.contains(&origin),
            "the far pump must unload the origin chunk"
        );
        assert!(
            !mgr.is_resident(origin),
            "the unload must actually remove the chunk, not just report it"
        );
        assert_eq!(mgr.get_block(wx, wy, wz), BlockId::Air);

        // Pump back until the chunk regenerates with its edit applied.
        while !mgr.is_resident(origin) && std::time::Instant::now() < deadline {
            mgr.update_streaming(origin, Season::Summer);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            mgr.is_resident(origin),
            "the return pump must regenerate the origin chunk"
        );
        assert_eq!(
            mgr.get_block(wx, wy, wz),
            BlockId::WheatStage1,
            "the wheat stage edit must survive unload/regeneration"
        );
        assert_eq!(
            mgr.chunk_edits(),
            &edits,
            "unload/regeneration must not mutate the persisted edit map"
        );

        // Drain the shared rayon pipeline before releasing the heavy lock.
        while !streaming_is_idle(&mgr) && std::time::Instant::now() < deadline {
            mgr.update_streaming(origin, Season::Summer);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            streaming_is_idle(&mgr),
            "the streaming pipeline must drain before the heavy lock is released"
        );
    }

    #[test]
    fn test_uniform_air_chunks_do_not_consume_mesh_budget() {
        let mut mgr = WorldManager::new(4);
        for dx in -2..=2 {
            for dz in -2..=2 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    let block = if cy == 0 && dx == 0 && dz == 0 {
                        BlockId::Stone
                    } else {
                        BlockId::Air
                    };
                    mgr.insert_chunk_for_test(pos, Chunk::new_uniform(block));
                }
            }
        }
        mgr.recompute_light_for_test();
        mgr.queue_all_loaded_for_test();
        assert!(mgr.dirty_mesh_queue_len() > 25);

        mgr.update_streaming(ChunkPos::new(0, 0, 0), Season::Summer);
        assert_eq!(mgr.dirty_mesh_queue_len(), 0);
    }

    // -----------------------------------------------------------------------
    // M007/S05-T02: season-keyed generation staleness and the bounded
    // swap-on-arrival rollover wave.
    // -----------------------------------------------------------------------

    /// 42 resident chunks (14 columns x 3 vertical levels), all inside an rd=4
    /// manager's unload radius, used as the rollover snapshot.
    fn insert_rollover_resident(mgr: &mut WorldManager) -> Vec<ChunkPos> {
        let mut positions = Vec::new();
        for dx in -3..=3 {
            for dz in 0..=1 {
                for cy in 0..=2 {
                    let pos = ChunkPos::new(dx, cy, dz);
                    mgr.insert_chunk_for_test(pos, Chunk::new_uniform(BlockId::Stone));
                    positions.push(pos);
                }
            }
        }
        positions
    }

    #[test]
    fn test_season_rollover_is_bounded_per_frame_and_keeps_every_chunk_resident() {
        let mut mgr = WorldManager::new(4);
        let resident = insert_rollover_resident(&mut mgr);
        assert_eq!(resident.len(), 42);
        assert_eq!(mgr.generation_season(), Season::Summer);
        let center = ChunkPos::new(0, 0, 0);

        // A season mismatch enqueues the whole resident set but dispatches only
        // one bounded slice: never a one-frame full-world remesh.
        mgr.update_streaming(center, Season::Winter);
        assert_eq!(mgr.season_rollover_target, Some(Season::Winter));
        assert_eq!(
            mgr.season_rollover.len(),
            resident.len() - SEASON_ROLLOVER_BUDGET,
            "the first call must dispatch exactly one bounded slice, not the whole world"
        );
        assert_eq!(
            mgr.generation_season(),
            Season::Summer,
            "the generation season settles only once the queue has drained"
        );
        for pos in &resident {
            assert!(mgr.is_resident(*pos), "resident chunk {pos:?} went absent");
        }

        // The wave drains over subsequent calls. No position may ever go absent:
        // a swap replaces contents in place, so physics and edits never see Air.
        let mut calls = 1usize;
        while mgr.generation_season() != Season::Winter && calls < 256 {
            mgr.update_streaming(center, Season::Winter);
            calls += 1;
            for pos in &resident {
                assert!(mgr.is_resident(*pos), "resident chunk {pos:?} went absent");
            }
        }
        assert_eq!(
            mgr.generation_season(),
            Season::Winter,
            "the rollover must settle on the requested season ({calls} calls)"
        );
        assert!(mgr.season_rollover_target.is_none());
        assert!(mgr.season_rollover.is_empty());

        // Steady state: once the wave has fully arrived, a stable season
        // re-dispatches nothing for resident chunks.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while resident.iter().any(|pos| mgr.pending_gen.contains(pos))
            && std::time::Instant::now() < deadline
        {
            mgr.update_streaming(center, Season::Winter);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        mgr.update_streaming(center, Season::Winter);
        assert!(mgr.season_rollover_target.is_none());
        assert!(mgr.season_rollover.is_empty());
        assert!(
            mgr.pending_gen.iter().all(|pos| !mgr.is_resident(*pos)),
            "a stable season must never re-dispatch a resident chunk for generation"
        );
    }

    /// One Summer/Winter disagreement: the world position and both block ids.
    struct SeasonalWitnessPoint {
        position: (i32, i32, i32),
        summer: BlockId,
        winter: BlockId,
    }

    /// The chunk holding the first two Summer/Winter disagreements for a seed.
    struct SeasonalWitness {
        chunk: ChunkPos,
        first: SeasonalWitnessPoint,
        second: SeasonalWitnessPoint,
    }

    /// The first two block positions where Summer and Winter disagree inside one
    /// chunk, searched over T01's known-land witness region for seed 1.
    fn find_seasonal_witness(seed: u32) -> SeasonalWitness {
        for cx in -2..=2 {
            for cz in -2..=2 {
                for cy in 0..=1 {
                    let pos = ChunkPos::new(cx, cy, cz);
                    let summer = generate_chunk_seeded(pos, seed, Season::Summer);
                    let winter = generate_chunk_seeded(pos, seed, Season::Winter);
                    let mut found = Vec::new();
                    for ly in 0..CHUNK_SIZE {
                        for lz in 0..CHUNK_SIZE {
                            for lx in 0..CHUNK_SIZE {
                                let s = summer.get(lx, ly, lz);
                                let w = winter.get(lx, ly, lz);
                                if s != w {
                                    let world = (
                                        cx * CHUNK_SIZE as i32 + lx as i32,
                                        cy * CHUNK_SIZE as i32 + ly as i32,
                                        cz * CHUNK_SIZE as i32 + lz as i32,
                                    );
                                    found.push(SeasonalWitnessPoint {
                                        position: world,
                                        summer: s,
                                        winter: w,
                                    });
                                    if found.len() == 2 {
                                        let second = found.pop().expect("two witnesses");
                                        let first = found.pop().expect("two witnesses");
                                        return SeasonalWitness {
                                            chunk: pos,
                                            first,
                                            second,
                                        };
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        panic!("seed {seed} has no seasonal surface change in the witness region");
    }

    #[test]
    fn test_seasonal_swap_reapplies_edits_and_replaces_content_in_place() {
        let _heavy = lock_heavy_streaming();
        let seed = 1;
        let witness = find_seasonal_witness(seed);
        let witness_chunk = witness.chunk;
        let (edit_pos, summer_at_edit, winter_at_edit) = (
            witness.first.position,
            witness.first.summer,
            witness.first.winter,
        );
        let (probe, summer_probe, winter_probe) = (
            witness.second.position,
            witness.second.summer,
            witness.second.winter,
        );
        assert_ne!(summer_at_edit, winter_at_edit);
        assert_ne!(summer_probe, winter_probe);

        let mut mgr = WorldManager::with_seed_and_edits(4, seed, ChunkEditMap::default());
        let mut column = Vec::new();
        for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
            let pos = ChunkPos::new(witness_chunk.x, cy, witness_chunk.z);
            mgr.insert_chunk_for_test(pos, generate_chunk_seeded(pos, seed, Season::Summer));
            column.push(pos);
        }

        // Mine the witness surface block. The edit is recorded in `chunk_edits`,
        // which is the only persisted per-chunk state, so the seasonal swap must
        // re-apply it: edits always win over the season.
        mgr.set_block_immediate(edit_pos.0, edit_pos.1, edit_pos.2, BlockId::Brick);
        assert_eq!(
            mgr.get_block(edit_pos.0, edit_pos.1, edit_pos.2),
            BlockId::Brick
        );
        assert_eq!(
            mgr.get_block(probe.0, probe.1, probe.2),
            summer_probe,
            "the untagged probe still carries Summer content before the wave"
        );

        let center = ChunkPos::new(witness_chunk.x, 0, witness_chunk.z);
        mgr.update_streaming(center, Season::Winter);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while mgr.get_block(probe.0, probe.1, probe.2) == summer_probe
            && std::time::Instant::now() < deadline
        {
            mgr.update_streaming(center, Season::Winter);
            std::thread::sleep(std::time::Duration::from_millis(2));
            for pos in &column {
                assert!(
                    mgr.is_resident(*pos),
                    "the wave removed {pos:?} instead of swapping it in place"
                );
            }
        }

        assert_eq!(
            mgr.get_block(probe.0, probe.1, probe.2),
            winter_probe,
            "the swapped chunk did not carry Winter content at ({}, {}, {})",
            probe.0,
            probe.1,
            probe.2
        );
        assert_eq!(
            mgr.get_block(edit_pos.0, edit_pos.1, edit_pos.2),
            BlockId::Brick,
            "a seasonal swap must never discard a mined block"
        );

        // Byte-level pin: the swapped chunk is exactly the Winter generation
        // with the single persisted edit layered back on top.
        let winter_chunk = generate_chunk_seeded(witness_chunk, seed, Season::Winter);
        let (_, edit_local) = world_to_chunk_and_local(edit_pos.0, edit_pos.1, edit_pos.2);
        for ly in 0..CHUNK_SIZE {
            for lz in 0..CHUNK_SIZE {
                for lx in 0..CHUNK_SIZE {
                    let (wx, wy, wz) = (
                        witness_chunk.x * CHUNK_SIZE as i32 + lx as i32,
                        witness_chunk.y * CHUNK_SIZE as i32 + ly as i32,
                        witness_chunk.z * CHUNK_SIZE as i32 + lz as i32,
                    );
                    let expected = if (lx, ly, lz) == edit_local {
                        BlockId::Brick
                    } else {
                        winter_chunk.get(lx, ly, lz)
                    };
                    assert_eq!(
                        mgr.get_block(wx, wy, wz),
                        expected,
                        "seasonal swap content at ({wx}, {wy}, {wz})"
                    );
                }
            }
        }

        // Light must be rebuilt for the swapped column. Grids are dropped first
        // because the column-ready trigger early-returns while they exist; the
        // per-column sequence guard makes the post-swap job win over any
        // pre-swap snapshot that is still in flight.
        let key = (witness_chunk.x, witness_chunk.z);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !(mgr.has_column_light(key.0, key.1)
            && !mgr.light_inflight.contains(&key)
            && !mgr.queued_light.contains(&key))
            && std::time::Instant::now() < deadline
        {
            mgr.update_streaming(center, Season::Winter);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            mgr.has_column_light(key.0, key.1),
            "the swapped column never relit: its grids were not dropped before the trigger"
        );
    }

    /// First non-beach Plains/Forest column near the origin: a seasonal
    /// snow-blanket witness that can be streamed inside a small rd=4 ring.
    fn find_non_beach_land_column(seed: u32) -> (i32, i32, i32) {
        use crate::world::terrain::{
            biome_at_seeded, terrain_height_at_seeded, Biome, BEACH_BAND, SEA_LEVEL,
        };
        for wz in -128..=128 {
            for wx in -128..=128 {
                let biome = biome_at_seeded(wx, wz, seed);
                if !matches!(biome, Biome::Plains | Biome::Forest) {
                    continue;
                }
                let h = terrain_height_at_seeded(wx, wz, seed);
                if h > SEA_LEVEL + BEACH_BAND {
                    return (wx, wz, h);
                }
            }
        }
        panic!("seed {seed} has no non-beach plains/forest column inside +-128 blocks");
    }

    /// The streaming pipeline is idle when no generation, meshing, or light
    /// work is in flight. Mirrors the release `streaming_budget` warm-up
    /// predicate (deliberately excludes `dirty_mesh_queue`, which keeps
    /// chunks outside render distance queued forever by design).
    fn streaming_is_idle(mgr: &WorldManager) -> bool {
        mgr.pending_gen.is_empty()
            && mgr.pending_mesh.is_empty()
            && mgr.pending_light.is_empty()
            && mgr.light_inflight.is_empty()
            && mgr.light_rx.is_empty()
    }

    /// Fill every x/z column a rd=4 manager's spiral could generate with a
    /// uniform-air chunk (never the witness column), so later pumps in the
    /// day-boundary test dispatch no new terrain and leave no large background
    /// backlog on the process-wide rayon pool. A fixture seam, like the
    /// uniform test chunks the mining/placement tests use.
    fn prefill_streaming_ring_with_air(world: &mut WorldManager, center: ChunkPos) {
        // rd=4 -> the manager's spiral reaches rd + 2 = 6 columns out.
        for dx in -6..=6 {
            for dz in -6..=6 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(center.x + dx, cy, center.z + dz);
                    if !world.is_resident(pos) {
                        world.insert_chunk_for_test(pos, Chunk::new_uniform(BlockId::Air));
                    }
                }
            }
        }
    }

    /// Accelerated day-boundary worldgen proof (M007/S05): a real
    /// [`WorldSession`] clock crossing `DAY_BOUNDARY_TICK` flips
    /// [`WorldSession::season`] — the exact derivation the Playing frame loop
    /// calls — and the following `update_streaming` call (the same one the
    /// Playing arm makes) rolls the resident witness surface into Winter.
    ///
    /// The pipeline is drained to idle before returning: the global rayon pool
    /// is shared by the whole lib test binary, so a test that leaves seasonal
    /// light/mesh work behind can starve sibling streaming tests.
    #[test]
    fn test_accelerated_day_boundary_rolls_the_live_session_into_winter() {
        use crate::world::daycycle;
        use crate::world::session::WorldSession;

        let _heavy = lock_heavy_streaming();
        let seed = 1;
        let (wx, wz, h) = find_non_beach_land_column(seed);
        let center = ChunkPos::new(
            wx.div_euclid(CHUNK_SIZE as i32),
            0,
            wz.div_euclid(CHUNK_SIZE as i32),
        );

        // Seed 1 starts in Spring; one-day seasons make day 3 Winter.
        let mut session = WorldSession::new_session(
            seed,
            std::path::PathBuf::from("/tmp/m007-day-boundary.mcvx"),
            1,
        );
        session.world.set_render_distance(4);
        session.player.position = glam::Vec3::new(wx as f32 + 0.5, (h + 4) as f32, wz as f32 + 0.5);
        session.sync_camera();

        // Day 2 is Autumn for seed 1. Start just before the day boundary.
        session.clock = daycycle::GameClock::from_day_and_time(2, daycycle::DAY_TICKS - 10);
        let start = std::time::Instant::now();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);

        // Warm the resident world in Autumn through the same derivation and
        // streaming call the frame loop uses.
        while std::time::Instant::now() < deadline
            && !(session.season() == Season::Autumn
                && session.world.get_block(wx, h, wz) == BlockId::Grass)
        {
            let season = session.season();
            session.world.update_streaming(center, season);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(session.season(), Season::Autumn);
        assert_eq!(
            session.world.generation_season(),
            Season::Autumn,
            "the Autumn warm-up never settled on the session's derived season"
        );
        assert_eq!(
            session.world.get_block(wx, h, wz),
            BlockId::Grass,
            "test premise: the witness surface is Grass on day 2 (Autumn)"
        );

        // Two accelerated Playing frames: the first arms the marker, the second
        // advances 1,200 ticks and crosses DAY_BOUNDARY_TICK.
        session.clock.tick(true, start, 60.0);
        session
            .clock
            .tick(true, start + std::time::Duration::from_secs(1), 60.0);
        assert_eq!(
            session.clock.day_index,
            crate::world::season::FIRST_WINTER_DAY,
            "test premise: seed 1 at one-day seasons reaches Winter on day 3"
        );
        assert_eq!(
            session.season(),
            Season::Winter,
            "the real clock crossing must derive Winter"
        );

        // The first frame-loop call snapshots the warmed resident set as the
        // rollover queue. Only then is the rest of the spiral prefilled, so
        // later pumps dispatch no new terrain.
        let mut wave_calls = 0usize;
        let season = session.season();
        session.world.update_streaming(center, season);
        wave_calls += 1;
        prefill_streaming_ring_with_air(&mut session.world, center);

        while std::time::Instant::now() < deadline
            && session.world.get_block(wx, h, wz) != BlockId::Snow
        {
            let season = session.season();
            session.world.update_streaming(center, season);
            wave_calls += 1;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            session.world.get_block(wx, h, wz),
            BlockId::Snow,
            "Winter worldgen never arrived at the player's stationary chunk \
             ({wx}, {h}, {wz}) after {wave_calls} frame-loop pumps"
        );

        // Drain so the wave settles and no background light/mesh work leaks
        // into sibling tests on the shared rayon pool.
        while std::time::Instant::now() < deadline && !streaming_is_idle(&session.world) {
            let season = session.season();
            session.world.update_streaming(center, season);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            streaming_is_idle(&session.world),
            "the day-boundary wave never settled after {wave_calls} frame-loop pumps"
        );
        assert_eq!(
            session.world.generation_season(),
            Season::Winter,
            "the settled world must be keyed on Winter"
        );
        assert_eq!(session.season(), Season::Winter);
        assert_eq!(session.world.get_block(wx, h, wz), BlockId::Snow);
        assert!(
            session.world.chunk_edits().is_empty(),
            "the seasonal rollover wrote chunk edits: season is derived data, never a save edit"
        );
    }

    /// Count-based bounded-wave proof (M007/S05): a live season change must
    /// arrive through the existing per-frame caps as a multi-frame wave, never
    /// as a one-frame full-world remesh, and it must never write a seasonal
    /// chunk edit.
    ///
    /// Count-based rather than timing-based so debug-mode CI is meaningful. The
    /// per-call ceiling is structural (the mesh drain budget) while the total
    /// across the wave exceeds it, which together make single-frame completion
    /// impossible. The end state is pinned on real generated content: the
    /// witness column's Grass surface becomes Snow, a pre-placed edit survives,
    /// and `chunk_edits` is byte-identical before and after the wave.
    #[test]
    fn test_season_change_rolls_as_a_bounded_multi_frame_wave() {
        let _heavy = lock_heavy_streaming();
        let seed = 1;
        let (wx, wz, h) = find_non_beach_land_column(seed);
        let center = ChunkPos::new(
            wx.div_euclid(CHUNK_SIZE as i32),
            0,
            wz.div_euclid(CHUNK_SIZE as i32),
        );

        let mut mgr = WorldManager::with_seed_and_edits(4, seed, ChunkEditMap::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);

        // Warm up at the plan's Spring baseline until the whole small ring is
        // resident and the pipeline is idle.
        let mut warmup_calls = 0usize;
        let mut idle_polls = 0usize;
        while std::time::Instant::now() < deadline {
            mgr.update_streaming(center, Season::Spring);
            warmup_calls += 1;
            if streaming_is_idle(&mgr) {
                idle_polls += 1;
                if idle_polls >= 4 {
                    break;
                }
            } else {
                idle_polls = 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            streaming_is_idle(&mgr),
            "warm-up never settled after {warmup_calls} pumps: generation, meshing, or light work is still in flight"
        );
        assert_eq!(mgr.generation_season(), Season::Spring);
        assert!(
            mgr.is_resident(ChunkPos::new(
                center.x,
                h.div_euclid(CHUNK_SIZE as i32),
                center.z
            )),
            "the warm-up streamed no witness chunk at {center:?}"
        );
        assert_eq!(
            mgr.get_block(wx, h, wz),
            BlockId::Grass,
            "test premise: the non-beach witness surface is Grass in Spring"
        );

        // Pre-place an edit on the air block directly above the surface: it
        // must survive the seasonal swap (edits always win).
        assert_eq!(mgr.get_block(wx, h + 1, wz), BlockId::Air);
        mgr.set_block_immediate(wx, h + 1, wz, BlockId::Brick);
        assert_eq!(mgr.get_block(wx, h + 1, wz), BlockId::Brick);
        let edits_before = mgr.chunk_edits().clone();

        // Ride the wave with the same call the frame loop makes. No call may
        // complete more than the mesh drain budget; the total must exceed it
        // across multiple calls.
        let mut wave_calls = 0usize;
        let mut total_completed_meshes = 0usize;
        let mut calls_with_meshes = 0usize;
        while std::time::Instant::now() < deadline {
            let (meshes, _unloaded) = mgr.update_streaming(center, Season::Winter);
            wave_calls += 1;
            assert!(
                meshes.len() <= MESH_DRAIN_BUDGET,
                "one frame completed {} meshes, above the {MESH_DRAIN_BUDGET}-mesh drain budget: the rollover regressed to a one-frame remesh",
                meshes.len()
            );
            total_completed_meshes += meshes.len();
            if !meshes.is_empty() {
                calls_with_meshes += 1;
            }
            if streaming_is_idle(&mgr) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert!(
            streaming_is_idle(&mgr),
            "the rollover wave never settled after {wave_calls} pumps ({total_completed_meshes} meshes so far)"
        );
        assert_eq!(
            mgr.generation_season(),
            Season::Winter,
            "the wave must settle on the requested season"
        );
        assert!(mgr.season_rollover_target.is_none());
        assert!(mgr.season_rollover.is_empty());
        assert!(
            wave_calls >= 2 && total_completed_meshes > MESH_DRAIN_BUDGET && calls_with_meshes >= 2,
            "the change completed {total_completed_meshes} meshes in {wave_calls} pumps \
             ({calls_with_meshes} with work): not a bounded multi-frame wave"
        );
        eprintln!(
            "season_wave: warmup_calls={warmup_calls} wave_calls={wave_calls} \
             completed_meshes={total_completed_meshes} calls_with_meshes={calls_with_meshes}"
        );

        // The swapped world is real Winter content, in place.
        assert_eq!(
            mgr.get_block(wx, h, wz),
            BlockId::Snow,
            "the witness surface at ({wx}, {h}, {wz}) did not become Winter blanket Snow"
        );
        assert_eq!(
            mgr.get_block(wx, h + 1, wz),
            BlockId::Brick,
            "the seasonal swap discarded a pre-placed edit"
        );

        // The invariant: seasonal regeneration is derived data only. It must
        // never add a chunk edit (water already cannot be one by construction).
        assert_eq!(
            mgr.chunk_edits(),
            &edits_before,
            "the rollover wave wrote seasonal chunk edits; edits must be player-driven only"
        );

        // Steady state: a settled Winter manager re-dispatches nothing.
        let (steady_meshes, _) = mgr.update_streaming(center, Season::Winter);
        assert!(
            steady_meshes.is_empty(),
            "a settled season completed {} meshes instead of staying steady",
            steady_meshes.len()
        );
        assert_eq!(mgr.generation_season(), Season::Winter);
        assert!(mgr.season_rollover_target.is_none());
    }

    #[test]
    fn test_forced_column_light_outranks_an_older_in_flight_snapshot() {
        let _heavy = lock_heavy_streaming();
        let mut mgr = WorldManager::new(4);
        insert_3x3_columns(&mut mgr, false, None);

        // An older light job for the column is already in flight, carrying a
        // grid computed from pre-swap blocks.
        let old_seq = 7u64;
        mgr.next_light_seq = old_seq;
        mgr.light_inflight.insert((0, 0));
        let stale = LightJobResult {
            trigger: (0, 0),
            seq: old_seq,
            epoch: mgr.light_epoch,
            grids: grids_for_column(0, 0, &LightGrid::new()),
            complete_columns: [(0, 0)].into_iter().collect(),
        };

        // The seasonal swap drops the column's grids and forces a fresh job.
        mgr.force_enqueue_light_column(0, 0);
        assert!(!mgr.has_column_light(0, 0));
        assert_eq!(
            mgr.pending_light.back().map(|&(_, _, seq)| seq),
            Some(old_seq + 1),
            "a forced column job must bypass the in-flight de-dupe"
        );

        // The stale snapshot arrives: it must be rejected, not stored.
        mgr.apply_light_result(stale);
        assert!(
            !mgr.has_column_light(0, 0),
            "a pre-swap light snapshot must never be stored"
        );
        assert_eq!(mgr.light_at_world(5, 5, 5), light::MAX_SKY_LIGHT);
        assert_eq!(
            mgr.light_applied_seq.get(&(0, 0)).copied(),
            Some(old_seq + 1),
            "the applied-sequence floor must survive the stale arrival"
        );

        // The forced job then lands on a worker and relights the column.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !mgr.has_column_light(0, 0) && std::time::Instant::now() < deadline {
            mgr.dispatch_light_jobs();
            mgr.drain_light_results();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            mgr.has_column_light(0, 0),
            "the forced column job must relight the swapped column"
        );
    }

    /// Insert every chunk of the 3x3 column neighborhood around (0,0), all as
    /// `block` except the optional stone chunk at the origin column's y = 0.
    fn insert_3x3_columns(mgr: &mut WorldManager, stone_center: bool, skip: Option<ChunkPos>) {
        for dx in -1..=1 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    if skip == Some(pos) {
                        continue;
                    }
                    let block = if stone_center && dx == 0 && dz == 0 && cy == 0 {
                        BlockId::Stone
                    } else {
                        BlockId::Air
                    };
                    mgr.insert_chunk_for_test(pos, Chunk::new_uniform(block));
                }
            }
        }
    }

    #[test]
    fn test_mesh_dispatch_waits_for_full_light_neighborhood() {
        let mut mgr = WorldManager::new(4);
        // Full 3x3 column ring around the stone chunk, but column (1,0) is
        // missing its top chunk, so it can never become light-ready yet.
        insert_3x3_columns(&mut mgr, true, Some(ChunkPos::new(1, MAX_CHUNK_Y, 0)));
        mgr.recompute_light_for_test();
        assert!(!mgr.has_column_light(1, 0));

        mgr.queue_all_loaded_for_test();
        let center = ChunkPos::new(0, 0, 0);
        assert!(mgr.dirty_mesh_queue.contains(&center));

        // Not dispatched while one halo column has no light.
        mgr.update_streaming(ChunkPos::new(0, 0, 0), Season::Summer);
        assert!(
            mgr.dirty_mesh_queue.contains(&center),
            "a chunk with an unlit halo column must stay queued"
        );
        assert!(!mgr.pending_mesh.contains(&center));

        // Completing the missing column lights it; dispatch may proceed.
        mgr.insert_chunk_for_test(
            ChunkPos::new(1, MAX_CHUNK_Y, 0),
            Chunk::new_uniform(BlockId::Air),
        );
        mgr.recompute_light_for_test();
        assert!(mgr.has_column_light(1, 0));
        mgr.update_streaming(ChunkPos::new(0, 0, 0), Season::Summer);
        assert!(!mgr.dirty_mesh_queue.contains(&center));
        assert!(mgr.pending_mesh.contains(&center));
    }

    /// Fill every column the default spiral can ask for with uniform air so a
    /// pumped `update_streaming` loop does not spawn real terrain generation
    /// work; tests then overwrite the columns they care about.
    fn prefill_spiral_with_air(mgr: &mut WorldManager) {
        let offsets = mgr.spiral_offsets.clone();
        for (dx, dz) in offsets {
            for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                mgr.insert_chunk_for_test(
                    ChunkPos::new(dx, cy, dz),
                    Chunk::new_uniform(BlockId::Air),
                );
            }
        }
    }

    fn grids_for_column(cx: i32, cz: i32, grid: &LightGrid) -> FxHashMap<ChunkPos, LightGrid> {
        (MIN_CHUNK_Y..=MAX_CHUNK_Y)
            .map(|cy| (ChunkPos::new(cx, cy, cz), grid.clone()))
            .collect()
    }

    #[test]
    fn test_completed_column_light_is_deferred_to_worker() {
        let _heavy = lock_heavy_streaming();
        let mut mgr = WorldManager::new(4);
        prefill_spiral_with_air(&mut mgr);
        // Make the centre column opaque enough that its light is not simply
        // the trivial all-sky answer.
        mgr.insert_chunk_for_test(ChunkPos::new(0, 0, 0), Chunk::new_uniform(BlockId::Stone));

        // The completion trigger must only enqueue: the frame thread never
        // runs the 3x3 light region inline.
        mgr.propagate_light_for_completed_column(0, 0);
        assert!(
            !mgr.has_column_light(0, 0),
            "light must not be computed inline"
        );
        assert_eq!(mgr.pending_light.len(), 1, "the column must be queued");

        // A later update dispatches the job to rayon; the grids land on a
        // subsequent update once the worker finishes. Deadline-based because a
        // single debug-mode 3x3 light region takes about a second in isolation
        // and the debug lib suite shares the rayon pool across ~600 parallel
        // tests, so a fixed 3 s iteration window is too tight; the iteration cap
        // still bounds the wait.
        let center = ChunkPos::new(0, 0, 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut pump = 0usize;
        while !mgr.has_column_light(0, 0) && pump < 20_000 && std::time::Instant::now() < deadline {
            mgr.update_streaming(center, Season::Summer);
            pump += 1;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            mgr.has_column_light(0, 0),
            "the worker light result must be applied eventually ({pump} bounded polls)"
        );
        assert!(mgr.has_light_neighborhood(0, 0));
        assert!(mgr.pending_light.is_empty());
        assert!(mgr.light_inflight.is_empty());
    }

    #[test]
    fn test_out_of_order_light_result_cannot_overwrite_newer_grid() {
        let mut mgr = WorldManager::new(4);
        insert_3x3_columns(&mut mgr, false, None);
        let complete: FxHashSet<(i32, i32)> = [(0, 0)].into_iter().collect();

        // A newer, correct result (fully lit) applies first.
        let newer = LightJobResult {
            trigger: (0, 0),
            seq: 2,
            epoch: mgr.light_epoch,
            grids: grids_for_column(0, 0, &LightGrid::full()),
            complete_columns: complete.clone(),
        };
        mgr.apply_light_result(newer);
        assert_eq!(mgr.light_at_world(5, 5, 5), light::MAX_SKY_LIGHT);

        // An older result whose snapshot still read a loading neighbour as air
        // would be over-lit; it must not overwrite the newer grids. It also
        // smuggles grids for a column its snapshot saw incomplete, which must
        // be dropped.
        let mut older_grids = grids_for_column(0, 0, &LightGrid::new());
        older_grids.extend(grids_for_column(1, 0, &LightGrid::full()));
        let older = LightJobResult {
            trigger: (0, 0),
            seq: 1,
            epoch: mgr.light_epoch,
            grids: older_grids,
            complete_columns: complete,
        };
        mgr.apply_light_result(older);

        assert_eq!(
            mgr.light_at_world(5, 5, 5),
            light::MAX_SKY_LIGHT,
            "an older sequence must not overwrite newer light"
        );
        assert!(
            !mgr.has_column_light(1, 0),
            "grids for columns the worker snapshot saw incomplete must be dropped"
        );
    }

    #[test]
    fn test_stale_epoch_light_result_is_discarded_and_requeued() {
        let mut mgr = WorldManager::new(4);
        insert_3x3_columns(&mut mgr, false, None);
        let stale = LightJobResult {
            trigger: (0, 0),
            seq: 1,
            epoch: mgr.light_epoch.wrapping_sub(1),
            grids: grids_for_column(0, 0, &LightGrid::full()),
            complete_columns: [(0, 0)].into_iter().collect(),
        };
        mgr.apply_light_result(stale);

        assert!(
            !mgr.has_column_light(0, 0),
            "a result that raced an edit must be discarded"
        );
        assert!(
            mgr.pending_light
                .iter()
                .any(|&(cx, cz, _)| (cx, cz) == (0, 0)),
            "the unlit column must be re-queued from a post-edit snapshot"
        );
    }

    #[test]
    fn test_light_diff_requeues_already_meshed_chunk() {
        let mut mgr = WorldManager::new(4);
        insert_3x3_columns(&mut mgr, false, None);
        mgr.recompute_light_for_test();

        let center = ChunkPos::new(0, 0, 0);
        assert_eq!(mgr.light_at_world(5, 5, 5), light::MAX_SKY_LIGHT);
        mgr.meshed_chunks.insert(center);
        mgr.dirty_mesh_queue.remove(&center);

        // A solid roof on the meshed chunk's own column shuts its sky shaft;
        // light now only bleeds in laterally, so the meshed chunk's grid changes
        // and its baked mesh is stale.
        mgr.insert_chunk_for_test(
            ChunkPos::new(0, MAX_CHUNK_Y, 0),
            Chunk::new_uniform(BlockId::Stone),
        );
        mgr.recompute_light_for_test();

        assert!(mgr.light_at_world(5, 5, 5) < light::MAX_SKY_LIGHT);
        assert!(
            mgr.dirty_mesh_queue.contains(&center),
            "a light change in a meshed chunk must re-queue it"
        );
    }

    #[test]
    fn test_loaded_edge_padded_halo_light_matches_grids() {
        // Unloads happen beyond render_distance + 2 while meshes exist only
        // within render_distance, so a rendered chunk always keeps its full
        // 3x3 halo ring resident; residual staleness fed by an unloaded column
        // therefore cannot reach a visible mesh.
        let mut mgr = WorldManager::new(4);
        insert_3x3_columns(&mut mgr, true, None);
        mgr.recompute_light_for_test();

        let center = ChunkPos::new(0, 0, 0);
        let padded = mgr.build_padded_chunk(center).expect("halo is resident");

        // Inner volume comes from the center chunk's own grid (stone chunk =
        // dark). The +X face halo comes from the air column at (1,0).
        assert_eq!(padded.light_at(1, 1, 1), 0);
        assert_eq!(padded.light_at(33, 1, 1), light::MAX_SKY_LIGHT);
        // +Y halo is open sky above the loaded world.
        assert_eq!(padded.light_at(17, 33, 17), light::MAX_SKY_LIGHT);

        // The 12 edge strips read the same world-space values as the manager
        // accessor, including the chunk-border seam cells.
        let cs = CHUNK_SIZE as i32;
        for &(px, py, pz) in &[
            (0usize, 0usize, 17usize),
            (cs as usize + 1, 0, 17),
            (17, 0, 0),
            (17, cs as usize + 1, 0),
            (0, 17, cs as usize + 1),
            (cs as usize + 1, 17, cs as usize + 1),
        ] {
            let wx = center.x * cs + px as i32 - 1;
            let wy = center.y * cs + py as i32 - 1;
            let wz = center.z * cs + pz as i32 - 1;
            assert_eq!(
                padded.light_at(px, py, pz),
                mgr.light_at_world(wx, wy, wz),
                "edge strip light at padded ({px},{py},{pz})"
            );
        }

        // Missing grids default to full sky light; outside the world the
        // physically meaningful values apply.
        assert_eq!(mgr.light_at_world(10_000, 10, 10_000), light::MAX_SKY_LIGHT);
        assert_eq!(mgr.light_at_world(0, (MAX_CHUNK_Y + 1) * cs, 0), 15);
        assert_eq!(mgr.light_at_world(0, MIN_CHUNK_Y * cs - 1, 0), 0);
    }

    /// Insert full columns for the 3x3 ring around (0,0) plus one extra column
    /// at x = 2. The extra column supplies the outer face neighbour of column
    /// (1,0), so a light-diff chunk there can be meshed synchronously inside
    /// `set_block_immediate`. Every chunk is handed to `build`, which lets a
    /// test hand-place overhangs and shafts before light is seeded.
    fn insert_light_edit_columns<F>(mgr: &mut WorldManager, mut build: F)
    where
        F: FnMut(ChunkPos) -> Chunk,
    {
        for dx in -1..=2 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    mgr.insert_chunk_for_test(pos, build(pos));
                }
            }
        }
    }

    /// Build the shared overhang fixture: a stone roof at world y = 4 spanning
    /// world x 16..=47 (chunk columns 0 and 1) and all z of chunk columns 0..1.
    /// `hole` optionally opens one roof cell, letting sky light down a shaft.
    fn overhang_chunk(pos: ChunkPos, hole: Option<(i32, i32)>) -> Chunk {
        let mut chunk = Chunk::new_uniform(BlockId::Air);
        if pos.y != 0 || pos.z != 0 {
            return chunk;
        }
        let base_x = pos.x * CHUNK_SIZE as i32;
        for world_x in 16..=47 {
            let lx = world_x - base_x;
            if !(0..CHUNK_SIZE as i32).contains(&lx) {
                continue;
            }
            for lz in 0..CHUNK_SIZE {
                let is_hole = hole == Some((world_x, lz as i32));
                if !is_hole {
                    chunk.set(lx as usize, 4, lz, BlockId::Stone);
                }
            }
        }
        chunk
    }

    #[test]
    fn test_break_under_overhang_remeshes_non_adjacent_light_diff_chunk() {
        let mut mgr = WorldManager::new(4);
        insert_light_edit_columns(&mut mgr, |pos| overhang_chunk(pos, None));
        mgr.recompute_light_for_test();

        // The edit sits at local x = 24 of chunk (0,0,0), nowhere near a chunk
        // boundary, so the voxel-adjacency set is exactly {(0,0,0)}.
        let edit_chunk = world_to_chunk_and_local(24, 4, 15).0;
        assert_eq!(edit_chunk, ChunkPos::new(0, 0, 0));
        assert_eq!(mgr.light_at_world(24, 4, 15), 0, "roof cell is opaque");
        let before_neighbor = mgr.light_at_world(32, 3, 15);
        assert_eq!(
            before_neighbor, 0,
            "under-roof cells of the neighbor chunk start dark (17+ steps from the open edge)"
        );

        let remeshed = mgr.set_block_immediate(24, 4, 15, BlockId::Air);

        assert_eq!(
            mgr.light_at_world(24, 4, 15),
            light::MAX_SKY_LIGHT,
            "the freed cell opens a sky shaft"
        );
        assert!(
            mgr.light_at_world(32, 3, 15) > before_neighbor,
            "light bleeds into the neighbor chunk under the roof"
        );

        let positions: Vec<ChunkPos> = remeshed.iter().map(|(p, _)| *p).collect();
        assert!(positions.contains(&edit_chunk), "the edited chunk remeshes");
        assert!(
            positions.contains(&ChunkPos::new(1, 0, 0)),
            "the light-diff chunk must remesh despite not being voxel-adjacent: {positions:?}"
        );
    }

    #[test]
    fn test_place_into_open_shaft_darkens_cells_below_and_remeshes() {
        let mut mgr = WorldManager::new(4);
        insert_light_edit_columns(&mut mgr, |pos| overhang_chunk(pos, Some((30, 15))));
        mgr.recompute_light_for_test();

        // The hole at (30,4,15) feeds a shaft: cells below it near the hole are
        // lit, including cells in the neighboring chunk.
        assert_eq!(
            mgr.light_at_world(30, 3, 15),
            light::MAX_SKY_LIGHT,
            "the open shaft is fully sky-lit"
        );
        let before = mgr.light_at_world(32, 3, 15);
        assert!(before > 0, "lateral bleed reaches the neighbor chunk");

        let remeshed = mgr.set_block_immediate(30, 4, 15, BlockId::Stone);

        assert!(
            mgr.light_at_world(32, 3, 15) < before,
            "sealing the shaft darkens cells below it"
        );
        let positions: Vec<ChunkPos> = remeshed.iter().map(|(p, _)| *p).collect();
        assert!(positions.contains(&ChunkPos::new(0, 0, 0)));
        assert!(
            positions.contains(&ChunkPos::new(1, 0, 0)),
            "the affected light-diff chunk remeshes: {positions:?}"
        );
    }

    #[test]
    fn test_light_neutral_edit_returns_only_voxel_adjacency_remesh_set() {
        let mut mgr = WorldManager::new(4);
        insert_light_edit_columns(&mut mgr, |_| Chunk::new_uniform(BlockId::Stone));
        mgr.recompute_light_for_test();

        // A fully sealed world is zero-light everywhere. Swapping one opaque
        // block type for another cannot change light, so the remesh set must
        // stay exactly the pre-light (voxel-adjacency) set: the interior chunk.
        assert_eq!(mgr.light_at_world(5, 5, 5), 0);
        let remeshed = mgr.set_block_immediate(5, 5, 5, BlockId::Cobblestone);
        let positions: Vec<ChunkPos> = remeshed.iter().map(|(p, _)| *p).collect();
        assert_eq!(positions, vec![ChunkPos::new(0, 0, 0)]);
        assert_eq!(mgr.light_at_world(5, 5, 5), 0);
    }

    /// Recorded greedy-mesh cost of real sky light. The same bounded
    /// fixed-seed terrain region is meshed twice: once with propagated light
    /// and once with every grid overwritten to uniform 15. The delta measures
    /// how many extra quads per-corner light variation costs (and the strict
    /// `real > uniform` assertion catches light that accidentally went uniform
    /// or never reached the mesher at all).
    #[test]
    fn quad_count_real_vs_uniform_light_measurement() {
        const SEED: u32 = 1337;
        // Measured region: 5x5 chunk columns x 6 chunk layers = 150 chunks,
        // i.e. 160x160 blocks of terrain. One resident halo column ring
        // supplies the face neighbours `build_padded_chunk` needs; the outer
        // halo is not measured.
        const RADIUS: i32 = 2;
        const HALO: i32 = 1;

        let mut mgr = WorldManager::with_seed_and_edits(6, SEED, ChunkEditMap::default());
        for cx in -RADIUS - HALO..=RADIUS + HALO {
            for cz in -RADIUS - HALO..=RADIUS + HALO {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(cx, cy, cz);
                    mgr.insert_chunk_for_test(
                        pos,
                        generate_chunk_seeded(pos, SEED, Season::Summer),
                    );
                }
            }
        }
        mgr.recompute_light_for_test();

        let measured: Vec<ChunkPos> = (-RADIUS..=RADIUS)
            .flat_map(|cx| {
                (-RADIUS..=RADIUS).flat_map(move |cz| {
                    (MIN_CHUNK_Y..=MAX_CHUNK_Y).map(move |cy| ChunkPos::new(cx, cy, cz))
                })
            })
            .collect();
        let mesh_total = |mgr: &WorldManager| -> usize {
            measured
                .iter()
                .map(|&pos| {
                    let padded = mgr
                        .build_padded_chunk(pos)
                        .expect("measured chunks keep their face-neighbour ring resident");
                    mesh_chunk_with(&padded, mgr.block_faces()).total_quads()
                })
                .sum()
        };

        let real = mesh_total(&mgr);

        // Uniform-light baseline: same geometry, every corner lit 15.
        for grid in mgr.light_grids.values_mut() {
            *grid = Arc::new(light::full_light_grid());
        }
        let uniform = mesh_total(&mgr);

        let ratio = real as f64 / uniform as f64;
        eprintln!(
            "sky-light quad measurement: {}x{} columns x {} layers = {} chunks; \
             real={} uniform={} ratio={:.3}",
            RADIUS * 2 + 1,
            RADIUS * 2 + 1,
            MAX_CHUNK_Y - MIN_CHUNK_Y + 1,
            measured.len(),
            real,
            uniform,
            ratio,
        );

        assert!(uniform > 0, "measurement region must contain visible faces");
        assert!(
            real > uniform,
            "per-corner light variation must split greedy merges: real {real} vs uniform {uniform}"
        );
        // Just above the measured ratio (113536 / 112424 = 1.010): real light
        // barely fragments this terrain, but the bound guards against a
        // runaway light-aware merge key while still catching uniform light.
        assert!(
            real * 4 <= uniform * 5,
            "light fragmentation must stay bounded (measured ratio 1.010): \
             real {real} vs uniform {uniform}"
        );
    }

    /// A face table built from a one-block pack stack: `mymod:ruby_block`
    /// occupies the first modded raw id and every face is layer 48.
    fn pack_faces() -> Arc<crate::content::faces::BlockFaces> {
        use crate::content::spec::{BlockAlpha, BlockEntry, BlockModel, BlockTextures, PackAsset};
        use crate::content::{build_registry, ContentRegistry, PackContentSpec, PackIdentity};

        let mut spec = PackContentSpec::default();
        spec.assets.insert(
            "ruby.png".to_string(),
            PackAsset {
                rgba: vec![0x5A; 1024],
                source_side: 16,
            },
        );
        spec.blocks.push(BlockEntry {
            id: "mymod:ruby_block".to_string(),
            display_name: None,
            textures: BlockTextures {
                all: Some("ruby.png".to_string()),
                ..BlockTextures::default()
            },
            hardness: 1.5,
            drop: None,
            tool: None,
            stack_limit: 64,

            model: BlockModel::Cube,
            alpha: BlockAlpha::Opaque,
        });
        let (registry, report) = build_registry(
            ContentRegistry::builtin(),
            &[(
                PackIdentity {
                    folder: "mymod".to_string(),
                    version: None,
                },
                spec,
            )],
        );
        assert_eq!(report.errors(), 0, "{:?}", report.diagnostics);
        Arc::new(crate::content::faces::BlockFaces::from_registry(&registry))
    }

    /// The session installs the pack-derived table on the manager; the edit
    /// path then meshes the modded cell at its authored layer instead of the
    /// built-in placeholder.
    #[test]
    fn test_set_block_immediate_uses_the_installed_face_table() {
        use crate::content::{PACK_LAYER_BASE, PLACEHOLDER_BLOCK_LAYER};
        use crate::world::block::BUILTIN_BLOCK_COUNT;

        let center = ChunkPos::new(0, 0, 0);
        let mut mgr = WorldManager::new(4);
        mgr.insert_chunk_for_test(center, Chunk::new_uniform(BlockId::Air));
        for dir in [
            ChunkPos::new(1, 0, 0),
            ChunkPos::new(-1, 0, 0),
            ChunkPos::new(0, 1, 0),
            ChunkPos::new(0, -1, 0),
            ChunkPos::new(0, 0, 1),
            ChunkPos::new(0, 0, -1),
        ] {
            mgr.insert_chunk_for_test(dir, Chunk::new_uniform(BlockId::Air));
        }

        // Before installation the built-in table applies: the modded id has no
        // entry there, so its faces use the reserved checker layer.
        assert_eq!(
            mgr.block_faces()
                .layer(BlockId::Modded(BUILTIN_BLOCK_COUNT), 0),
            PLACEHOLDER_BLOCK_LAYER
        );

        let faces = pack_faces();
        mgr.set_block_faces(Arc::clone(&faces));
        assert!(Arc::ptr_eq(mgr.block_faces(), &faces));

        let modded = BlockId::Modded(BUILTIN_BLOCK_COUNT);
        let remeshed = mgr.set_block_immediate(5, 5, 5, modded);
        assert_eq!(remeshed.len(), 1, "the edited chunk is remeshed");
        let (pos, mesh) = &remeshed[0];
        assert_eq!(*pos, center);
        assert_eq!(mesh.total_quads(), 6, "one isolated cell emits six faces");
        for (dir, bucket) in mesh.buckets.iter().enumerate() {
            assert_eq!(bucket.len(), 1, "bucket {dir} must hold one quad");
            assert_eq!(
                bucket[0].unpack().6,
                PACK_LAYER_BASE,
                "bucket {dir} must sample the authored pack layer"
            );
        }
    }

    /// A chunk whose only content is water must still be dispatched through
    /// the mesher: a solidity-only fast skip used to drop it silently.
    #[test]
    fn test_water_only_chunk_is_dispatched_and_meshes_water_quads() {
        let _heavy = lock_heavy_streaming();
        let center = ChunkPos::new(0, 0, 0);
        let mut mgr = WorldManager::new(4);
        for dx in -1..=1 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    let chunk = if pos == center {
                        Chunk::new_uniform(BlockId::Water)
                    } else {
                        Chunk::new_uniform(BlockId::Air)
                    };
                    mgr.insert_chunk_for_test(pos, chunk);
                }
            }
        }
        mgr.recompute_light_for_test();

        let padded = mgr
            .build_padded_chunk(center)
            .expect("the center keeps its full face-neighbour ring");
        assert!(padded.has_any_liquid, "water reaches the padded snapshot");
        assert!(!padded.has_any_solid, "water is not solid");
        let direct = mesh_chunk_with(&padded, mgr.block_faces());
        assert!(!direct.is_empty(), "a water-only mesh is not empty");
        assert_eq!(
            direct.total_quads(),
            0,
            "no water quad enters an opaque bucket"
        );
        assert!(direct.water_quad_count() > 0, "water faces are emitted");

        mgr.queue_all_loaded_for_test();
        mgr.update_streaming(center, Season::Summer);
        assert!(
            mgr.pending_mesh.contains(&center),
            "the water-only chunk must not be dropped by the no-solid fast skip"
        );

        // Deadline-based for the same reason as the persistence pump: the debug
        // suite's parallel load can delay a shared-pool worker well past the
        // isolated cost. The iteration cap keeps the wait finite.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut result = None;
        let mut pump = 0usize;
        while result.is_none() && pump < 10_000 && std::time::Instant::now() < deadline {
            let (completed, _) = mgr.update_streaming(center, Season::Summer);
            if let Some((_, mesh)) = completed.iter().find(|(pos, _)| *pos == center) {
                result = Some(mesh.clone());
            }
            pump += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mesh = result.unwrap_or_else(|| {
            panic!("the water-only chunk must publish a mesh inside the bounded pump window ({pump} polls)")
        });
        assert!(!mesh.is_empty(), "the published water mesh is not empty");
        assert_eq!(mesh.total_quads(), 0, "the opaque path stays untouched");
        assert!(
            mesh.water_quad_count() > 0,
            "the published mesh carries water"
        );
    }

    /// The uniform-Air fast clear must keep firing only for `is_uniform() ==
    /// Air`; a water-bearing chunk is not Air and must never be cleared as if
    /// it had nothing to draw.
    #[test]
    fn test_uniform_air_fast_clear_ignores_water_chunks() {
        let center = ChunkPos::new(0, 0, 0);
        let mut mgr = WorldManager::new(4);
        for dx in -1..=1 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    mgr.insert_chunk_for_test(pos, Chunk::new_uniform(BlockId::Air));
                }
            }
        }
        // Air twin: the fast clear marks it meshed without a worker dispatch.
        mgr.queue_all_loaded_for_test();
        mgr.update_streaming(center, Season::Summer);
        assert!(
            mgr.meshed_chunks.contains(&center),
            "a uniform-Air chunk is still fast-cleared"
        );
        assert!(
            !mgr.pending_mesh.contains(&center),
            "a uniform-Air chunk is not dispatched"
        );

        // Water twin: same position, uniform Water instead of Air. It must not
        // be swallowed by the Air fast clear.
        let mut water_mgr = WorldManager::new(4);
        for dx in -1..=1 {
            for dz in -1..=1 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(dx, cy, dz);
                    let chunk = if pos == center {
                        Chunk::new_uniform(BlockId::Water)
                    } else {
                        Chunk::new_uniform(BlockId::Air)
                    };
                    water_mgr.insert_chunk_for_test(pos, chunk);
                }
            }
        }
        water_mgr.recompute_light_for_test();
        water_mgr.queue_all_loaded_for_test();
        water_mgr.update_streaming(center, Season::Summer);
        assert!(
            water_mgr.pending_mesh.contains(&center),
            "a uniform-Water chunk is dispatched, not fast-cleared"
        );
    }

    /// Worldgen water never becomes a `ChunkEditMap` entry: generating a real
    /// ocean region leaves the edit map empty, and T02 already rejects Water on
    /// every persistence path.
    #[test]
    fn test_generated_water_never_enters_chunk_edits() {
        let mut mgr = WorldManager::with_seed_and_edits(4, 1337, ChunkEditMap::default());
        let mut water_cells = 0usize;
        for cx in -3..=3 {
            for cz in -3..=3 {
                for cy in MIN_CHUNK_Y..=MAX_CHUNK_Y {
                    let pos = ChunkPos::new(cx, cy, cz);
                    let chunk = generate_chunk_seeded(pos, 1337, Season::Summer);
                    for ly in 0..CHUNK_SIZE {
                        for lz in 0..CHUNK_SIZE {
                            for lx in 0..CHUNK_SIZE {
                                if chunk.get(lx, ly, lz) == BlockId::Water {
                                    water_cells += 1;
                                }
                            }
                        }
                    }
                    mgr.insert_chunk_for_test(pos, chunk);
                }
            }
        }
        assert!(water_cells > 0, "the generated region must contain water");
        assert!(
            mgr.chunk_edits().is_empty(),
            "worldgen water must never create an edit entry"
        );
    }

    /// Headless ocean-crossing acceptance test (M007/S03-T02, reworked for
    /// D087 in M007/S08-T07).
    ///
    /// Drives the exact production physics seam and per-frame order from the
    /// playing frame in `src/main.rs`: `Player::update` first, then
    /// `WorldManager::update_streaming` around the player's new chunk. The
    /// player falls into a generated ocean, idles down away from the surface
    /// (D087: water sinks an idle body), rises with `jump_or_up`, then swims
    /// across with a bounded jump cadence to the far shore, where it finishes
    /// standing on land above `SEA_LEVEL`.
    ///
    /// Before the run, the crossing is bounded by a pure, chunk-free scan: seed
    /// 12345 has an Ocean column at (0, 0) with h = 8 (raw h 14 deepened by the
    /// ocean-depth bonus), and the first column at or above `SEA_LEVEL` along
    /// the +Z axis is the far shore. The
    /// whole route is then known to be Ocean, so no assertion chases a moving
    /// target and no chunk has to exist to compute the bounds.
    ///
    /// This is the slice's highest-risk proof because it couples three things:
    /// the swim constants, worldgen Water residency, and streaming ahead of the
    /// player. `WorldManager::get_block` returns Air for a non-resident chunk,
    /// so a lagging pipeline silently removes the water branch; every frame runs
    /// behind a bounded residency gate, and the sink/rise assertions fail
    /// loudly if the body approaches the seabed instead of the surface.
    ///
    /// Determinism and bounds: fixed `dt = 1/60`, an explicit frame budget per
    /// phase, and bounded polling for both the warm-up and the per-frame gate,
    /// so the test can never hang. Every panic names the stage (bounds,
    /// warm-up, entry, sink, rise, crossing, streaming-gate), the seed, the
    /// axis, the crossing distance and the relevant frame/poll budget, so a
    /// regression pinpoints which stage stalled.
    ///
    /// Honesty note: this acceptance test makes no damage claim of its own.
    /// `Player::update` measures dry-land fall distance, while the fall,
    /// drowning, and starvation damage rules live in `player::survival` and are
    /// applied by `WorldSession::tick_survival` (M008/S04); water contact cancels
    /// a fall. The assertions here are mechanics only: positions, sink/rise and
    /// `on_ground`.
    #[test]
    fn test_acceptance_swim_ocean_crossing() {
        let _heavy = lock_heavy_streaming();
        use crate::player::physics::{InputState, Player, PLAYER_HALF_WIDTH};
        use crate::world::terrain::{biome_at_seeded, terrain_height_at_seeded, Biome, SEA_LEVEL};
        use std::time::Duration;

        const SEED: u32 = 12345;
        /// Forward axis for the crossing: +Z (`CROSSING_AXIS`).
        const AXIS_STEP: i32 = 1;
        const CROSSING_AXIS: &str = "+Z";
        const RENDER_DISTANCE: i32 = 4;
        const DT: f32 = 1.0 / 60.0;
        const WARMUP_POLL_CAP: usize = 20_000;
        const GATE_POLL_CAP: usize = 20_000;
        const ENTRY_FRAME_CAP: usize = 600;
        const SINK_FRAMES: usize = 60;
        const RISE_FRAME_CAP: usize = 120;
        const CROSSING_FRAME_CAP: usize = 9_000;
        const SEABED_MARGIN: f32 = 2.0;
        /// D087 crossing cadence: with no buoyancy, a forward-only swimmer
        /// sinks the whole crossing. Jump engages whenever the body is at or
        /// below the top face of the water column and releases as soon as the
        /// body rises above it, so the swim band stays near the surface without
        /// ever holding the body there.
        const SWIM_JUMP_AT_OR_BELOW: f32 = SEA_LEVEL as f32 + 1.0;

        // ---- 1. Bound the crossing before any chunk exists (pure scan) ----
        let ocean_start = (0..512)
            .find(|&d| {
                let (wx, wz) = (0, AXIS_STEP * d);
                biome_at_seeded(wx, wz, SEED) == Biome::Ocean
                    && terrain_height_at_seeded(wx, wz, SEED) < SEA_LEVEL
            })
            .unwrap_or_else(|| {
                panic!(
                    "test_acceptance_swim_ocean_crossing stage 'bounds': seed {SEED} axis \
                     {CROSSING_AXIS}: no Ocean column (h < SEA_LEVEL {SEA_LEVEL}) within 512 \
                     blocks of (0, 0)"
                )
            });
        let far_shore = (ocean_start + 1..4096)
            .find(|&d| {
                let (wx, wz) = (0, AXIS_STEP * d);
                terrain_height_at_seeded(wx, wz, SEED) >= SEA_LEVEL
            })
            .unwrap_or_else(|| {
                panic!(
                    "test_acceptance_swim_ocean_crossing stage 'bounds': seed {SEED} axis \
                     {CROSSING_AXIS}: no far shore (h >= SEA_LEVEL {SEA_LEVEL}) within 4096 \
                     blocks after ocean column {ocean_start}"
                )
            });
        assert!(
            far_shore > ocean_start + 1,
            "test_acceptance_swim_ocean_crossing stage 'bounds': seed {SEED} axis \
             {CROSSING_AXIS} needs a multi-column ocean, got ocean_start={ocean_start} \
             far_shore={far_shore} ({} columns)",
            far_shore - ocean_start
        );
        let crossing_distance = far_shore - ocean_start;
        let spawn_column_x = 0;
        let spawn_column_z = AXIS_STEP * ocean_start;
        let far_shore_axis = (AXIS_STEP * far_shore) as f32;
        let seabed_height = terrain_height_at_seeded(spawn_column_x, spawn_column_z, SEED);
        assert!(
            seabed_height < SEA_LEVEL,
            "test_acceptance_swim_ocean_crossing stage 'bounds': seed {SEED} axis \
             {CROSSING_AXIS}: spawn column ({spawn_column_x}, {spawn_column_z}) has h={seabed_height}, \
             not below SEA_LEVEL {SEA_LEVEL}"
        );

        // ---- 2. Warm the spawn column through the real streaming seam ----
        let mut mgr =
            WorldManager::with_seed_and_edits(RENDER_DISTANCE, SEED, ChunkEditMap::default());
        let start_chunk = ChunkPos::new(0, 0, 0);
        let mut warmup_polls = 0usize;
        while mgr.get_block(spawn_column_x, SEA_LEVEL, spawn_column_z) != BlockId::Water {
            assert!(
                warmup_polls < WARMUP_POLL_CAP,
                "test_acceptance_swim_ocean_crossing stage 'warm-up': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, budget \
                 {WARMUP_POLL_CAP} polls: spawn-column Water at ({spawn_column_x}, {SEA_LEVEL}, \
                 {spawn_column_z}) was still non-resident after {warmup_polls} bounded \
                 update_streaming polls ({} chunks loaded)",
                mgr.loaded_chunk_count()
            );
            mgr.update_streaming(start_chunk, Season::Summer);
            warmup_polls += 1;
            std::thread::sleep(Duration::from_millis(1));
        }

        /// Production-seam harness: `step` is one playing frame (physics first,
        /// then streaming), preceded by a bounded stream-ahead residency gate.
        struct Harness {
            player: Player,
            mgr: WorldManager,
            frames: usize,
            gate_polls: usize,
            gate_worst_polls: usize,
        }

        impl Harness {
            fn feet_block(&self) -> BlockId {
                self.mgr.get_block(
                    self.player.position.x.floor() as i32,
                    (self.player.position.y + 1e-4).floor() as i32,
                    self.player.position.z.floor() as i32,
                )
            }

            fn axis_position(&self) -> f32 {
                self.player.position.z * AXIS_STEP as f32
            }

            /// Bounded streaming-ahead gate. The real game gives the pipeline
            /// about 16 ms of wall time per frame while the player swims at
            /// roughly 2.5 m/s, and rd=4 keeps the chunk under the player
            /// resident well before arrival. A headless loop advances sim-time
            /// far faster than wall time, so the test waits (1 ms polls, bounded
            /// cap) until the water column the player occupies is actually
            /// resident instead of silently reading Air for a non-resident
            /// chunk. This never changes the per-frame order: it is a
            /// precondition wait before the frame's physics step.
            fn ensure_water_resident(&mut self, cap: usize, crossing_distance: i32) {
                let col_x = self.player.position.x.floor() as i32;
                let col_z = self.player.position.z.floor() as i32;
                if terrain_height_at_seeded(col_x, col_z, SEED) >= SEA_LEVEL {
                    // Dry land: the water branch is not at stake, so nothing to gate.
                    return;
                }
                let (center, _) = world_to_chunk_and_local(col_x, SEA_LEVEL, col_z);
                let mut polls = 0usize;
                while self.mgr.get_block(col_x, SEA_LEVEL, col_z) != BlockId::Water {
                    assert!(
                        polls < cap,
                        "test_acceptance_swim_ocean_crossing stage 'streaming-gate': seed \
                         {SEED} axis {CROSSING_AXIS} distance {crossing_distance} blocks, frame \
                         {}, position {:?}: Water at column ({col_x}, {col_z}) was still \
                         non-resident after {polls} bounded update_streaming polls (cap {cap}); a \
                         non-resident chunk reads as Air, which silently removes the water branch",
                        self.frames,
                        self.player.position
                    );
                    self.mgr.update_streaming(center, Season::Summer);
                    polls += 1;
                    self.gate_polls += 1;
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.gate_worst_polls = self.gate_worst_polls.max(polls);
            }

            fn step(&mut self, input: &InputState, crossing_distance: i32) {
                self.ensure_water_resident(GATE_POLL_CAP, crossing_distance);
                // Production order (src/main.rs playing frame): physics first,
                // then streaming around the player's new chunk.
                self.player
                    .update(DT, input, |x, y, z| self.mgr.get_block(x, y, z));
                let (center, _) = world_to_chunk_and_local(
                    self.player.position.x.floor() as i32,
                    self.player.position.y.floor() as i32,
                    self.player.position.z.floor() as i32,
                );
                self.mgr.update_streaming(center, Season::Summer);
                self.frames += 1;
            }
        }

        let mut harness = Harness {
            player: Player::new(glam::Vec3::new(
                spawn_column_x as f32 + 0.5,
                SEA_LEVEL as f32 + 3.0,
                spawn_column_z as f32 + 0.5,
            )),
            mgr,
            frames: 0,
            gate_polls: 0,
            gate_worst_polls: 0,
        };
        harness.player.fly_mode = false;
        harness.player.yaw = if AXIS_STEP > 0 {
            std::f32::consts::FRAC_PI_2
        } else {
            -std::f32::consts::FRAC_PI_2
        };
        let (sin_yaw, cos_yaw) = harness.player.yaw.sin_cos();
        assert!(
            (sin_yaw - AXIS_STEP as f32).abs() < 1e-3 && cos_yaw.abs() < 1e-3,
            "test_acceptance_swim_ocean_crossing stage 'setup': yaw fixture must put forward \
             along {CROSSING_AXIS}, got sin(yaw)={sin_yaw} cos(yaw)={cos_yaw}"
        );

        // ---- 3. Phase 1: entry — fall from above into the water column ----
        let idle_input = InputState::default();
        let mut entry_frame = None;
        for frame in 0..ENTRY_FRAME_CAP {
            harness.step(&idle_input, crossing_distance);
            if harness.feet_block() == BlockId::Water {
                entry_frame = Some(frame);
                break;
            }
            assert!(
                harness.player.position.y > seabed_height as f32 + SEABED_MARGIN,
                "test_acceptance_swim_ocean_crossing stage 'entry': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame budget \
                 {ENTRY_FRAME_CAP}: fell to y={} at frame {frame} before the feet block became \
                 Water (seabed h={seabed_height}, margin {SEABED_MARGIN})",
                harness.player.position.y
            );
        }
        let entry_frame = entry_frame.unwrap_or_else(|| {
            panic!(
                "test_acceptance_swim_ocean_crossing stage 'entry': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame budget \
                 {ENTRY_FRAME_CAP}: the feet block never became Water (final position {:?})",
                harness.player.position
            )
        });
        assert!(
            harness.player.position.y > SEA_LEVEL as f32 - 1.0,
            "test_acceptance_swim_ocean_crossing stage 'entry': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: entered water at y={} on frame \
             {entry_frame}, far below the surface (SEA_LEVEL {SEA_LEVEL}); the body fell through \
             the surface instead of stopping in it",
            harness.player.position.y
        );

        // ---- 4. Phase 2: sink — released idle, the body descends away from
        // the surface (D087: water drags + applies gravity; no surface lock) ----
        let sink_start_y = harness.player.position.y;
        let mut sink_min_y = sink_start_y;
        let mut sink_water_frames = 0usize;
        for frame in 0..SINK_FRAMES {
            harness.step(&idle_input, crossing_distance);
            let y = harness.player.position.y;
            sink_min_y = sink_min_y.min(y);
            if harness.feet_block() == BlockId::Water {
                sink_water_frames += 1;
            }
            assert!(
                !harness.player.on_ground,
                "test_acceptance_swim_ocean_crossing stage 'sink': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame {frame}/{SINK_FRAMES} \
                 (global frame {}): an idle sinking body touched ground at y={y} (seabed \
                 h={seabed_height}); water must not hold the body at the surface",
                harness.frames
            );
            assert!(
                y > seabed_height as f32 + SEABED_MARGIN,
                "test_acceptance_swim_ocean_crossing stage 'sink': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame {frame}/{SINK_FRAMES}: \
                 the body sank to y={y} (seabed h={seabed_height}, margin {SEABED_MARGIN}) before \
                 the idle-sink proof completed",
            );
        }
        assert!(
            sink_start_y - sink_min_y > 2.0,
            "test_acceptance_swim_ocean_crossing stage 'sink': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks, {SINK_FRAMES}-frame budget: an \
             idle submerged body only dropped from y={sink_start_y} to y={sink_min_y}; D087 \
             requires it to sink away from the surface"
        );
        assert!(
            sink_min_y > seabed_height as f32 + SEABED_MARGIN,
            "test_acceptance_swim_ocean_crossing stage 'sink': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: the body reached y={sink_min_y} \
             at its lowest (seabed h={seabed_height}, margin {SEABED_MARGIN})"
        );
        assert!(
            sink_water_frames > SINK_FRAMES / 2,
            "test_acceptance_swim_ocean_crossing stage 'sink': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: only {sink_water_frames}/\
             {SINK_FRAMES} frames had Water at the feet, so the idle sink was not in the water \
             column"
        );

        // ---- 5. Phase 3: rise — jump_or_up climbs and clears the surface ----
        let rise_input = InputState {
            jump_or_up: true,
            ..InputState::default()
        };
        let rise_start_y = harness.player.position.y;
        let mut rise_max_y = rise_start_y;
        let mut rise_submerged_frames = 0usize;
        for frame in 0..RISE_FRAME_CAP {
            harness.step(&rise_input, crossing_distance);
            rise_max_y = rise_max_y.max(harness.player.position.y);
            if harness.feet_block() == BlockId::Water {
                rise_submerged_frames += 1;
            }
            assert!(
                !harness.player.on_ground,
                "test_acceptance_swim_ocean_crossing stage 'rise': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame {frame}/\
                 {RISE_FRAME_CAP}: a swimming body touched ground at y={}",
                harness.player.position.y
            );
        }
        assert!(
            rise_submerged_frames > 0,
            "test_acceptance_swim_ocean_crossing stage 'rise': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks, {RISE_FRAME_CAP}-frame budget: \
             jump_or_up never acted on a submerged body ({rise_submerged_frames} submerged frames)"
        );
        let water_top = SEA_LEVEL as f32 + 1.0;
        assert!(
            rise_max_y > water_top,
            "test_acceptance_swim_ocean_crossing stage 'rise': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks, frame budget \
             {RISE_FRAME_CAP}: holding jump_or_up rose from y={rise_start_y} to only \
             y={rise_max_y}, never clearing the top of the water column (y > {water_top})"
        );
        assert!(
            rise_max_y > rise_start_y + 0.1,
            "test_acceptance_swim_ocean_crossing stage 'rise': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: holding jump_or_up did not raise \
             the body (start {rise_start_y}, max {rise_max_y})"
        );

        // ---- 6. Phase 4: crossing — forward plus a bounded jump cadence ----
        let gate_polls_before_crossing = harness.gate_polls;
        let crossing_start_axis = harness.axis_position();
        let mut crossing_min_y = f32::MAX;
        let mut crossing_water_frames = 0usize;
        let mut crossing_jump_frames = 0usize;
        let mut landed = None;
        for frame in 0..CROSSING_FRAME_CAP {
            // D087 cadence: tap Jump whenever the body is at or below the water
            // top; release as soon as it rises above. This holds a swim band
            // near the surface instead of sinking to the seabed or locking at
            // the surface.
            let crossing_input = InputState {
                forward: true,
                jump_or_up: harness.player.position.y <= SWIM_JUMP_AT_OR_BELOW,
                ..InputState::default()
            };
            if crossing_input.jump_or_up {
                crossing_jump_frames += 1;
            }
            harness.step(&crossing_input, crossing_distance);
            crossing_min_y = crossing_min_y.min(harness.player.position.y);
            if harness.feet_block() == BlockId::Water {
                crossing_water_frames += 1;
            }
            assert!(
                harness.player.position.y > seabed_height as f32 + SEABED_MARGIN,
                "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame {frame}/\
                 {CROSSING_FRAME_CAP}: sank to y={} at axis position {:.1} (seabed \
                 h={seabed_height}); the body walked the seabed instead of swimming",
                harness.player.position.y,
                harness.axis_position()
            );
            if harness.player.on_ground
                && harness.player.position.y <= SEA_LEVEL as f32
                && harness.axis_position() + PLAYER_HALF_WIDTH < far_shore_axis
            {
                panic!(
                    "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
                     {CROSSING_AXIS} distance {crossing_distance} blocks, frame {frame}/\
                     {CROSSING_FRAME_CAP}: touched ground at y={} axis position {:.1} while its \
                     body box was still short of the far-shore column {far_shore_axis}; the body \
                     walked the seabed instead of swimming",
                    harness.player.position.y,
                    harness.axis_position()
                );
            }
            if harness.axis_position() >= far_shore_axis
                && harness.player.on_ground
                && harness.player.position.y > SEA_LEVEL as f32
            {
                landed = Some(frame);
                break;
            }
        }
        let landed = landed.unwrap_or_else(|| {
            panic!(
                "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
                 {CROSSING_AXIS} distance {crossing_distance} blocks, frame budget \
                 {CROSSING_FRAME_CAP}: never reached the far shore at axis position \
                 {far_shore_axis} standing on land above SEA_LEVEL {SEA_LEVEL} (final position \
                 {:?}, on_ground {}, started at axis position {crossing_start_axis})",
                harness.player.position, harness.player.on_ground
            )
        });
        assert!(
            crossing_water_frames > 500,
            "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: only {crossing_water_frames}/\
             {CROSSING_FRAME_CAP} frames had Water at the feet, so the body did not swim the ocean"
        );
        assert!(
            crossing_jump_frames > 0,
            "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: the bounded jump cadence never \
             engaged, so the body could not hold a swim band above the seabed"
        );
        assert!(
            crossing_min_y > seabed_height as f32 + SEABED_MARGIN,
            "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: the body reached y={crossing_min_y} \
             at its lowest (seabed h={seabed_height}, margin {SEABED_MARGIN})"
        );
        let support = harness.mgr.get_block(
            harness.player.position.x.floor() as i32,
            (harness.player.position.y - 1.0).floor() as i32,
            harness.player.position.z.floor() as i32,
        );
        assert!(
            support.is_solid(),
            "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
             {CROSSING_AXIS} distance {crossing_distance} blocks: finished on_ground at {:?} but \
             the supporting block is {support:?}, not solid land",
            harness.player.position
        );
        let crossing_gate_polls = harness.gate_polls - gate_polls_before_crossing;
        assert!(
            crossing_gate_polls > 0,
            "test_acceptance_swim_ocean_crossing stage 'crossing': seed {SEED} axis \
             {CROSSING_AXIS}: the streaming gate never waited during the {crossing_distance}-block \
             crossing, so streaming-ahead-of-the-player was not exercised"
        );

        eprintln!(
            "test_acceptance_swim_ocean_crossing: seed={SEED} axis={CROSSING_AXIS} \
             distance={crossing_distance} blocks frames={} (entry={entry_frame}, landed={landed}) \
             sink={sink_start_y:.3}->{sink_min_y:.3} sink_water_frames={sink_water_frames} \
             rise={rise_start_y:.3}->{rise_max_y:.3} rise_submerged_frames={rise_submerged_frames} \
             crossing_water_frames={crossing_water_frames} crossing_jump_frames={crossing_jump_frames} \
             gate_polls={} (worst {} polls)",
            harness.frames, harness.gate_polls, harness.gate_worst_polls
        );
    }

    /// Frame-time harness for `WorldManager::update_streaming` (M007/S01).
    ///
    /// Ignored by default and release-only: the repo's tuned release profile
    /// (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`) is what ships, and
    /// debug-mode timings are not meaningful. Run it with:
    ///
    /// ```text
    /// cargo test --locked --release --lib -- --ignored streaming_budget
    /// ```
    ///
    /// It builds a real manager at `DEFAULT_RENDER_DISTANCE`, warms the initial
    /// ring up so the first measured step is not just cold-cache dispatch, then
    /// steps the streaming center `STEPS` chunks in +X and times each
    /// `update_streaming` call. Asserts the MEM229 dispatch targets (p95 ≤ 8 ms,
    /// max ≤ 16 ms) and prints sample count plus p50/p95/max/mean so the numbers
    /// can be recorded for the pre/post-rewrite comparison. Append `--nocapture`
    /// when the test passes: libtest hides the measurement line on success (a
    /// failing run always prints it with the captured output).
    ///
    /// Only the main-thread call is timed: terrain generation and greedy meshing
    /// stay on rayon workers, exactly as they do in the frame loop.
    #[test]
    #[ignore = "release-only frame-time harness: cargo test --locked --release --lib -- --ignored streaming_budget"]
    fn streaming_budget() {
        use crate::settings::DEFAULT_RENDER_DISTANCE;
        use std::time::{Duration, Instant};

        // Serialise against the village-enabled twin below: both measure the
        // main-thread dispatch cost while the shared rayon pool runs light and
        // mesh jobs, and a concurrent tenant would poison both distributions.
        let _guard = lock_heavy_streaming();

        // More than the 32-chunk minimum crossing in the slice plan.
        const STEPS: usize = 40;
        const P95_BUDGET: Duration = Duration::from_millis(8);
        const MAX_BUDGET: Duration = Duration::from_millis(16);

        if cfg!(debug_assertions) {
            panic!(
                "streaming_budget measures release timings: rerun with \
                 `cargo test --locked --release --lib -- --ignored streaming_budget`"
            );
        }

        let mut mgr = WorldManager::new(DEFAULT_RENDER_DISTANCE);
        let start = ChunkPos::new(0, 0, 0);

        // Warm up so every measured step pays the steady-state dispatch cost
        // instead of the one-time cold fill of the initial ring. Bounded by both
        // the idle-poll count and the iteration cap so a slow machine cannot
        // hang the test.
        let warmup_start = Instant::now();
        let mut warmup_calls = 0usize;
        let mut idle_polls = 0usize;
        for _ in 0..2000 {
            mgr.update_streaming(start, Season::Summer);
            warmup_calls += 1;
            if mgr.pending_gen.is_empty()
                && mgr.pending_mesh.is_empty()
                && mgr.pending_light.is_empty()
                && mgr.light_inflight.is_empty()
                && mgr.light_rx.is_empty()
            {
                idle_polls += 1;
                if idle_polls >= 4 {
                    break;
                }
            } else {
                idle_polls = 0;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let warmup_elapsed = warmup_start.elapsed();

        let mut samples: Vec<Duration> = Vec::with_capacity(STEPS);
        let mut meshes_completed = 0usize;
        for step in 1..=STEPS {
            let center = ChunkPos::new(start.x + step as i32, start.y, start.z);
            let t0 = Instant::now();
            let (meshes, _unloaded) = mgr.update_streaming(center, Season::Summer);
            samples.push(t0.elapsed());
            meshes_completed += meshes.len();
            // Roughly one frame of slack so background workers keep feeding the
            // channels; the harness times only the main-thread call itself.
            std::thread::sleep(Duration::from_millis(2));
        }
        // Let the decoupled light/mesh pipeline settle after the measured
        // crossing. These calls are not timed; they only make the "pipeline
        // actually ran" negative control count the work the crossing started.
        for _ in 0..400 {
            let (meshes, _) = mgr.update_streaming(
                ChunkPos::new(start.x + STEPS as i32, 0, start.z),
                Season::Summer,
            );
            meshes_completed += meshes.len();
            if mgr.pending_light.is_empty()
                && mgr.light_inflight.is_empty()
                && mgr.light_rx.is_empty()
                && mgr.pending_mesh.is_empty()
                && mgr.dirty_mesh_queue.is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let loaded_chunks = mgr.loaded_chunk_count();

        let mut sorted = samples.clone();
        sorted.sort();
        let pct = |p: f64| -> Duration {
            let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
            sorted[idx]
        };
        let p50 = pct(0.50);
        let p95 = pct(0.95);
        let max = *sorted.last().expect("at least one measured step");
        let mean_ms =
            samples.iter().map(|d| d.as_secs_f64()).sum::<f64>() / samples.len() as f64 * 1000.0;

        eprintln!(
            "streaming_budget: samples={} warmup_calls={} warmup={:.2}s \
             p50={:.3}ms p95={:.3}ms max={:.3}ms mean={:.3}ms \
             meshes={} loaded={} targets: p95<={:.0}ms max<={:.0}ms (release, rd={})",
            samples.len(),
            warmup_calls,
            warmup_elapsed.as_secs_f64(),
            p50.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0,
            max.as_secs_f64() * 1000.0,
            mean_ms,
            meshes_completed,
            loaded_chunks,
            P95_BUDGET.as_secs_f64() * 1000.0,
            MAX_BUDGET.as_secs_f64() * 1000.0,
            DEFAULT_RENDER_DISTANCE,
        );

        assert_eq!(samples.len(), STEPS, "every step must be timed");
        // Negative control: the crossing must actually stream. A stalled rayon
        // pipeline (or an empty drain) would make every call trivially cheap, so
        // a green harness without this guard would be lying about the load it
        // measured.
        assert!(
            meshes_completed >= STEPS,
            "only {meshes_completed} completed meshes over {STEPS} steps: the streaming pipeline did not run"
        );
        // The 32-chunk/frame dispatch budget means a 40-chunk crossing only
        // streams a fraction of the rd=16 ring before the settling pump runs;
        // the pump then fills it. A floor of 1024 chunks proves the crossing
        // streamed a real ring, not just the warmup leftovers.
        assert!(
            loaded_chunks >= 1024,
            "only {loaded_chunks} chunks resident after settling a {STEPS}-chunk crossing at rd={DEFAULT_RENDER_DISTANCE}: \
             the harness did not exercise real streaming"
        );
        assert!(
            p95 <= P95_BUDGET,
            "p95 update_streaming cost {:.3}ms exceeds the {:.0}ms MEM229 budget: {sorted:?}",
            p95.as_secs_f64() * 1000.0,
            P95_BUDGET.as_secs_f64() * 1000.0,
        );
        assert!(
            max <= MAX_BUDGET,
            "max update_streaming cost {:.3}ms exceeds the {:.0}ms MEM229 budget: {sorted:?}",
            max.as_secs_f64() * 1000.0,
            MAX_BUDGET.as_secs_f64() * 1000.0,
        );
    }

    /// Village-enabled twin of [`streaming_budget`] (M015/S03-T05).
    ///
    /// The M007 dispatch harness measures a catalog-less manager. This one
    /// installs the accepted checked-in village catalog and the cached seed-14
    /// spawn column, then crosses the same 40 chunks at the same release
    /// profile, so any per-chunk cost the village plan adds to the frame-thread
    /// dispatch path shows up in the distribution. The negative control counts
    /// plan cells that actually landed in resident chunks, so a village-free
    /// measurement cannot green the budget claim.
    ///
    /// Release-only and ignored: run it two or three times on an idle machine
    /// and record the whole distribution, not one lucky retry.
    ///
    /// ```text
    /// cargo test --locked --release --lib -- --ignored streaming_budget_villages --nocapture
    /// ```
    #[test]
    #[ignore = "release-only village frame-time harness: cargo test --locked --release --lib -- --ignored streaming_budget_villages"]
    fn streaming_budget_villages() {
        use crate::settings::DEFAULT_RENDER_DISTANCE;
        use std::time::{Duration, Instant};

        // Same crossing length as the catalog-less harness: more than the
        // 32-chunk minimum crossing in the slice plan.
        const STEPS: usize = 40;
        const P95_BUDGET: Duration = Duration::from_millis(8);
        const MAX_BUDGET: Duration = Duration::from_millis(16);
        const SEED: u32 = VILLAGE_MANAGER_SEED;
        const CELLS_FLOOR: usize = 1000;

        if cfg!(debug_assertions) {
            panic!(
                "streaming_budget_villages measures release timings: rerun with \
                 `cargo test --locked --release --lib -- --ignored streaming_budget_villages`"
            );
        }

        // Serialise against `streaming_budget` and the other heavy harnesses:
        // light jobs saturate the global rayon pool.
        let _guard = lock_heavy_streaming();

        let (catalog, diagnostics) = VillageCatalog::load_sorted(Path::new(WORLDGEN_DIR));
        assert!(
            diagnostics.is_empty(),
            "village diagnostics: {diagnostics:?}"
        );
        assert_eq!(catalog.len(), 1, "the checked-in catalog has one village");
        let catalog = Arc::new(catalog);
        let spawn = find_spawn_column(SEED);

        // Seed 14, not `WorldManager::new`'s 1337 default: the installed plan
        // and the generated terrain must share one seed for the negative
        // control to see real village cells.
        let mut mgr = WorldManager::with_seed_and_edits(
            DEFAULT_RENDER_DISTANCE,
            SEED,
            ChunkEditMap::default(),
        );
        mgr.set_village_catalog(Arc::clone(&catalog), spawn);

        // Warm up away from the village (cx -6..-4), so the initial ring is
        // paid before measurement and the pinned village is not preloaded.
        let warmup_center = ChunkPos::new(20, 0, 0);
        let warmup_start = Instant::now();
        let mut warmup_calls = 0usize;
        let mut idle_polls = 0usize;
        for _ in 0..2000 {
            mgr.update_streaming(warmup_center, Season::Summer);
            warmup_calls += 1;
            if mgr.pending_gen.is_empty()
                && mgr.pending_mesh.is_empty()
                && mgr.pending_light.is_empty()
                && mgr.light_inflight.is_empty()
                && mgr.light_rx.is_empty()
            {
                idle_polls += 1;
                if idle_polls >= 4 {
                    break;
                }
            } else {
                idle_polls = 0;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let warmup_elapsed = warmup_start.elapsed();

        let mut samples: Vec<Duration> = Vec::with_capacity(STEPS);
        let mut meshes_completed = 0usize;
        for step in 1..=STEPS {
            let center = ChunkPos::new(warmup_center.x - step as i32, 0, 0);
            let t0 = Instant::now();
            let (meshes, _unloaded) = mgr.update_streaming(center, Season::Summer);
            samples.push(t0.elapsed());
            meshes_completed += meshes.len();
            // Roughly one frame of slack so background workers keep feeding
            // the channels; only the main-thread call is timed.
            std::thread::sleep(Duration::from_millis(2));
        }
        // Untimed settle pump: the crossing ends at x=-20 with the village
        // (cx -6..-4) inside the render radius, so these frames stream the
        // plan chunks the measured crossing merely dispatched.
        let settle_center = ChunkPos::new(warmup_center.x - STEPS as i32, 0, 0);
        for _ in 0..400 {
            let (meshes, _) = mgr.update_streaming(settle_center, Season::Summer);
            meshes_completed += meshes.len();
            // `pending_gen` is part of the settle predicate here (unlike the
            // catalog-less harness): the village chunks dispatched late in the
            // crossing must be resident before the negative control counts
            // plan cells. Light/mesh can be momentarily empty while a
            // generation job is still in flight on the shared pool.
            if mgr.pending_gen.is_empty()
                && mgr.pending_light.is_empty()
                && mgr.light_inflight.is_empty()
                && mgr.light_rx.is_empty()
                && mgr.pending_mesh.is_empty()
                && mgr.dirty_mesh_queue.is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Negative control: every plan cell resident in the manager must match
        // the plan's block. A village-free run (missing catalog, dropped spawn
        // column, wrong seed) would see plain terrain here and count ~0.
        let plan = village_plan_with_spawn(VILLAGE_MANAGER_CELL, SEED, &catalog, spawn)
            .expect("the pinned seed-14 village cell must plan");
        let cs = CHUNK_SIZE as i32;
        let plan_chunks: Vec<ChunkPos> = {
            let mut positions = Vec::new();
            for cx in plan.bounds.min_x.div_euclid(cs)..=plan.bounds.max_x.div_euclid(cs) {
                for cz in plan.bounds.min_z.div_euclid(cs)..=plan.bounds.max_z.div_euclid(cs) {
                    for cy in plan.bounds.min_y.div_euclid(cs)..=plan.bounds.max_y.div_euclid(cs) {
                        let pos = ChunkPos::new(cx, cy, cz);
                        if !plan.cells_for_chunk(pos).is_empty() {
                            positions.push(pos);
                        }
                    }
                }
            }
            positions
        };

        // A slower machine can still be mid-ring after the fixed settle pump.
        // Wait (untimed, bounded by wall clock) until every plan chunk is
        // resident, so the count below describes the whole pinned village
        // instead of whichever chunk happened to arrive first.
        let plan_deadline = Instant::now() + Duration::from_secs(120);
        while plan_chunks.iter().any(|pos| !mgr.chunks.contains_key(pos))
            && Instant::now() < plan_deadline
        {
            let (meshes, _) = mgr.update_streaming(settle_center, Season::Summer);
            meshes_completed += meshes.len();
            std::thread::sleep(Duration::from_millis(2));
        }
        let loaded_chunks = mgr.loaded_chunk_count();
        let plan_chunk_count = plan_chunks.len();
        let resident_plan_chunks = plan_chunks
            .iter()
            .filter(|pos| mgr.chunks.contains_key(*pos))
            .count();
        let mut village_cells = 0usize;
        for &pos in &plan_chunks {
            for cell in plan.cells_for_chunk(pos) {
                if mgr.get_block(cell.world[0], cell.world[1], cell.world[2])
                    == BlockId::from_raw(cell.block)
                {
                    village_cells += 1;
                }
            }
        }

        let mut sorted = samples.clone();
        sorted.sort();
        let pct = |p: f64| -> Duration {
            let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
            sorted[idx]
        };
        let p50 = pct(0.50);
        let p95 = pct(0.95);
        let max = *sorted.last().expect("at least one measured step");
        let mean_ms =
            samples.iter().map(|d| d.as_secs_f64()).sum::<f64>() / samples.len() as f64 * 1000.0;

        eprintln!(
            "streaming_budget_villages: samples={} warmup_calls={} warmup={:.2}s \
             p50={:.3}ms p95={:.3}ms max={:.3}ms mean={:.3}ms \
             meshes={} loaded={} village_cells={} plan_chunks={} resident_plan_chunks={} \
             targets: p95<={:.0}ms max<={:.0}ms (release, rd={})",
            samples.len(),
            warmup_calls,
            warmup_elapsed.as_secs_f64(),
            p50.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0,
            max.as_secs_f64() * 1000.0,
            mean_ms,
            meshes_completed,
            loaded_chunks,
            village_cells,
            plan_chunk_count,
            resident_plan_chunks,
            P95_BUDGET.as_secs_f64() * 1000.0,
            MAX_BUDGET.as_secs_f64() * 1000.0,
            DEFAULT_RENDER_DISTANCE,
        );

        assert_eq!(samples.len(), STEPS, "every step must be timed");
        assert!(
            meshes_completed >= STEPS,
            "only {meshes_completed} completed meshes over {STEPS} steps: the streaming \
             pipeline did not run"
        );
        assert!(
            loaded_chunks >= 1024,
            "only {loaded_chunks} chunks resident after settling a {STEPS}-chunk crossing at \
             rd={DEFAULT_RENDER_DISTANCE}: the harness did not exercise real streaming"
        );
        assert!(
            village_cells >= CELLS_FLOOR,
            "only {village_cells} resident cells match the pinned village plan (expected ~2962): \
             this run measured village-free terrain, so its budget says nothing about villages"
        );
        assert!(
            p95 <= P95_BUDGET,
            "village-enabled p95 update_streaming cost {:.3}ms exceeds the {:.0}ms MEM229 budget: \
             {sorted:?}",
            p95.as_secs_f64() * 1000.0,
            P95_BUDGET.as_secs_f64() * 1000.0,
        );
        assert!(
            max <= MAX_BUDGET,
            "village-enabled max update_streaming cost {:.3}ms exceeds the {:.0}ms MEM229 budget: \
             {sorted:?}",
            max.as_secs_f64() * 1000.0,
            MAX_BUDGET.as_secs_f64() * 1000.0,
        );
    }

    /// T02: the default generation path carries no pack rules, and the
    /// installed `Arc` is the exact one read back by `worldgen_rules`.
    #[test]
    fn default_manager_has_no_worldgen_rules_and_install_round_trips() {
        let mut mgr = WorldManager::new(4);
        assert!(mgr.worldgen_rules().is_empty());

        let rules: Arc<[WorldgenRule]> = Arc::from(vec![WorldgenRule::Ore {
            block: BlockId::Brick,
            replace: BlockId::Stone,
            min_y: 4,
            max_y: 40,
            vein: 4,
            attempts: 8,
        }]);
        mgr.set_worldgen_rules(Arc::clone(&rules));
        assert!(Arc::ptr_eq(mgr.worldgen_rules(), &rules));
        assert_eq!(mgr.worldgen_rules().len(), 1);
    }

    /// T02 streaming proof: chunks generated through the real rayon dispatch
    /// carry the installed rules, so an authored ore reaches resident terrain.
    /// The rules-less baseline is regenerated for the same positions and used
    /// to separate rule-placed cells from ruin Brick: every cell this rule
    /// added must be a Stone cell that empty-rule generation left untouched
    /// and must fall inside the authored Y band.
    #[test]
    fn streaming_generation_uses_installed_worldgen_rules() {
        let _heavy = lock_heavy_streaming();
        const SEED: u32 = 1337;
        const MIN_Y: i32 = 4;
        const MAX_Y: i32 = 40;
        // Wall-clock bound, not a poll count: sibling light-job tests flood the
        // shared rayon pool, so a short poll window can starve the two
        // generation tasks even though the wiring is correct.
        const WAIT: std::time::Duration = std::time::Duration::from_secs(300);

        let mut mgr = WorldManager::with_seed_and_edits(4, SEED, ChunkEditMap::default());
        mgr.set_worldgen_rules(Arc::from(vec![WorldgenRule::Ore {
            block: BlockId::Brick,
            replace: BlockId::Stone,
            min_y: MIN_Y,
            max_y: MAX_Y,
            vein: 4,
            attempts: 8,
        }]));

        let center = ChunkPos::new(0, 0, 0);
        let surface_layers = [ChunkPos::new(0, 0, 0), ChunkPos::new(0, 1, 0)];
        // One real streaming frame dispatches the centre column's generation
        // tasks through the production rayon closure; consume their results
        // directly so the assertion does not depend on pool scheduling.
        mgr.update_streaming(center, Season::Summer);
        let mut received = 0usize;
        while received < surface_layers.len() {
            let (pos, chunk) = mgr
                .gen_rx
                .recv_timeout(WAIT)
                .expect("authored-rule generation dispatch never produced a surface layer");
            mgr.pending_gen.remove(&pos);
            if surface_layers.contains(&pos) {
                received += 1;
            }
            mgr.insert_chunk_for_test(pos, chunk);
        }

        let mut placed = 0usize;
        for pos in surface_layers {
            let generated = mgr
                .chunks
                .get(&pos)
                .expect("streamed surface layer is resident");
            let baseline = generate_chunk_seeded(pos, SEED, Season::Summer);
            for ly in 0..CHUNK_SIZE {
                for lz in 0..CHUNK_SIZE {
                    for lx in 0..CHUNK_SIZE {
                        if generated.get(lx, ly, lz) != BlockId::Brick
                            || baseline.get(lx, ly, lz) == BlockId::Brick
                        {
                            // Not authored by this rule (pre-existing ruin brick).
                            continue;
                        }
                        placed += 1;
                        let wy = pos.y * CHUNK_SIZE as i32 + ly as i32;
                        assert!(
                            (MIN_Y..=MAX_Y).contains(&wy),
                            "rule brick at wy {wy} escaped the authored band {MIN_Y}..={MAX_Y}"
                        );
                        assert_eq!(
                            baseline.get(lx, ly, lz),
                            BlockId::Stone,
                            "rule brick at ({lx}, {ly}, {lz}) in {pos:?} replaced a non-Stone cell"
                        );
                    }
                }
            }
        }
        assert!(
            placed > 0,
            "the streamed chunks contain no cell authored by the installed ore rule"
        );
    }

    // -----------------------------------------------------------------------
    // M015/S03-T01: village context plumbing, spawn column cache and rollover
    // -----------------------------------------------------------------------

    const VILLAGE_MANAGER_SEED: u32 = 14;
    const VILLAGE_MANAGER_CELL: VillageCell = VillageCell { x: -1, z: 0 };

    /// The accepted checked-in catalog, guaranteed to load without diagnostics.
    fn checked_in_village_catalog() -> VillageCatalog {
        let (catalog, diagnostics) = VillageCatalog::load_sorted(Path::new(WORLDGEN_DIR));
        assert!(
            diagnostics.is_empty(),
            "village diagnostics: {diagnostics:?}"
        );
        assert!(!catalog.is_empty(), "checked-in village catalog must load");
        catalog
    }

    /// The seed-14 village plan this slice pins. The spawn column is expected
    /// to be `(0, 0)`; the assertion proves the cache matches the real search.
    fn seed_14_village<'a>(catalog: &'a VillageCatalog) -> VillagePlan<'a> {
        let spawn = find_spawn_column(VILLAGE_MANAGER_SEED);
        assert_eq!(spawn, (0, 0), "seed-14 spawn column is pinned");
        village_plan_with_spawn(VILLAGE_MANAGER_CELL, VILLAGE_MANAGER_SEED, catalog, spawn)
            .expect("the pinned seed-14 village cell must plan")
    }

    /// A chunk inside `plan`'s bounds that actually receives village cells.
    fn first_village_chunk(plan: &VillagePlan<'_>) -> ChunkPos {
        let cs = CHUNK_SIZE as i32;
        for cx in plan.bounds.min_x.div_euclid(cs)..=plan.bounds.max_x.div_euclid(cs) {
            for cz in plan.bounds.min_z.div_euclid(cs)..=plan.bounds.max_z.div_euclid(cs) {
                for cy in plan.bounds.min_y.div_euclid(cs)..=plan.bounds.max_y.div_euclid(cs) {
                    let pos = ChunkPos::new(cx, cy, cz);
                    if !plan.cells_for_chunk(pos).is_empty() {
                        return pos;
                    }
                }
            }
        }
        panic!("the pinned village plan has no emitting chunk");
    }

    fn local_cell(world: [i32; 3]) -> (usize, usize, usize) {
        let cs = CHUNK_SIZE as i32;
        (
            world[0].rem_euclid(cs) as usize,
            world[1].rem_euclid(cs) as usize,
            world[2].rem_euclid(cs) as usize,
        )
    }

    fn assert_chunks_identical(a: &Chunk, b: &Chunk, context: &str) {
        for ly in 0..CHUNK_SIZE {
            for lz in 0..CHUNK_SIZE {
                for lx in 0..CHUNK_SIZE {
                    assert_eq!(
                        a.get(lx, ly, lz),
                        b.get(lx, ly, lz),
                        "{context}: block differs at ({lx}, {ly}, {lz})"
                    );
                }
            }
        }
    }

    /// The helper both dispatch sites share must carry all four context fields
    /// unchanged (and the empty context must be genuinely empty).
    #[test]
    fn gen_context_carries_catalog_spawn_and_rules() {
        let catalog = checked_in_village_catalog();
        let rules = [WorldgenRule::Ore {
            block: BlockId::Brick,
            replace: BlockId::Stone,
            min_y: 4,
            max_y: 40,
            vein: 4,
            attempts: 8,
        }];
        let spawn = (12, -34);

        // A distinct runtime catalog, built from the builtin master's own
        // prefabs: equal content, separate allocation, so pointer identity
        // proves the context carries the handle rather than a copy.
        let builtin = StructureCatalog::builtin();
        let structures = StructureCatalog::from_prefabs(
            builtin
                .names()
                .filter_map(|name| builtin.get(name).cloned())
                .collect(),
        );
        assert_eq!(
            &structures, builtin,
            "the clone must stay semantically equal"
        );

        let ctx = gen_context(&rules, Some(&catalog), Some(spawn), Some(&structures));
        assert_eq!(ctx.rules.len(), 1);
        assert!(
            matches!(ctx.villages, Some(installed) if std::ptr::eq(installed, &catalog)),
            "the catalog pointer must be carried, not a copy"
        );
        assert_eq!(ctx.spawn_column, Some(spawn));
        assert!(
            matches!(ctx.structures, Some(installed) if std::ptr::eq(installed, &structures)),
            "the structure catalog pointer must be carried, not a copy"
        );

        let empty = gen_context(&[], None, None, None);
        assert!(empty.rules.is_empty());
        assert!(empty.villages.is_none());
        assert_eq!(empty.spawn_column, None);
        assert!(
            empty.structures.is_none(),
            "a headless context falls through to the builtin master"
        );
    }

    /// The manager must carry an installed structure catalog into every
    /// generation job and drop it back to the builtin master path on `None`.
    /// Generation itself is proven by the terrain-level tests; this pins the
    /// manager field that feeds them.
    #[test]
    fn manager_carries_the_installed_structure_catalog() {
        let mut mgr = WorldManager::with_seed_and_edits(4, 1337, ChunkEditMap::default());
        assert!(
            mgr.structure_catalog().is_none(),
            "a new manager starts on the builtin master path"
        );

        let builtin = StructureCatalog::builtin();
        let installed = Arc::new(StructureCatalog::from_prefabs(
            builtin
                .names()
                .filter_map(|name| builtin.get(name).cloned())
                .collect(),
        ));
        mgr.set_structure_catalog(Some(Arc::clone(&installed)));
        assert!(
            matches!(mgr.structure_catalog(), Some(current) if Arc::ptr_eq(current, &installed)),
            "the manager must store the installed handle, not a copy"
        );

        mgr.set_structure_catalog(None);
        assert!(
            mgr.structure_catalog().is_none(),
            "clearing the catalog returns generation to the builtin master"
        );
    }

    /// With the catalog installed, every plan cell this chunk owns must land in
    /// the generated chunk (the last-pass village assembly actually ran).
    #[test]
    fn village_cells_land_in_a_generated_chunk() {
        let catalog = checked_in_village_catalog();
        let plan = seed_14_village(&catalog);
        let spawn = find_spawn_column(VILLAGE_MANAGER_SEED);
        let ctx = gen_context(&[], Some(&catalog), Some(spawn), None);
        let cs = CHUNK_SIZE as i32;
        let mut measured_chunks = 0usize;
        let mut measured_cells = 0usize;

        for cx in plan.bounds.min_x.div_euclid(cs)..=plan.bounds.max_x.div_euclid(cs) {
            for cz in plan.bounds.min_z.div_euclid(cs)..=plan.bounds.max_z.div_euclid(cs) {
                for cy in plan.bounds.min_y.div_euclid(cs)..=plan.bounds.max_y.div_euclid(cs) {
                    let pos = ChunkPos::new(cx, cy, cz);
                    let cells = plan.cells_for_chunk(pos);
                    if cells.is_empty() {
                        continue;
                    }
                    let chunk = generate_chunk_with_context(
                        pos,
                        VILLAGE_MANAGER_SEED,
                        Season::Summer,
                        &ctx,
                    );
                    for cell in &cells {
                        let (lx, ly, lz) = local_cell(cell.world);
                        assert_eq!(
                            chunk.get(lx, ly, lz),
                            BlockId::from_raw(cell.block),
                            "village cell {:?} missing from generated chunk {pos:?}",
                            cell.world
                        );
                        measured_cells += 1;
                    }
                    measured_chunks += 1;
                }
            }
        }

        assert!(
            measured_chunks > 0,
            "no chunk in the plan bounds holds cells"
        );
        assert!(measured_cells > 0, "the plan emitted no village cells");
    }

    /// A spawn column inside the plan bounds trips the 64-block exclusion, so
    /// the plan is rejected and generation is byte-identical to the legacy
    /// seam (the negative half of the spawn-column cache).
    #[test]
    fn spawn_column_inside_the_plan_bounds_suppresses_village_cells() {
        let catalog = checked_in_village_catalog();
        let plan = seed_14_village(&catalog);
        let pos = first_village_chunk(&plan);
        let plan_cells = plan.cells_for_chunk(pos);
        assert!(!plan_cells.is_empty());

        let real_spawn = find_spawn_column(VILLAGE_MANAGER_SEED);
        let suppressed = gen_context(
            &[],
            Some(&catalog),
            Some((plan.anchor[0], plan.anchor[1])),
            None,
        );
        let with_village = gen_context(&[], Some(&catalog), Some(real_spawn), None);
        let legacy = generate_chunk_seeded(pos, VILLAGE_MANAGER_SEED, Season::Summer);
        let rejected =
            generate_chunk_with_context(pos, VILLAGE_MANAGER_SEED, Season::Summer, &suppressed);
        let assembled =
            generate_chunk_with_context(pos, VILLAGE_MANAGER_SEED, Season::Summer, &with_village);

        assert_chunks_identical(
            &rejected,
            &legacy,
            "spawn-excluded generation must equal the legacy seam byte-for-byte",
        );
        let differing = plan_cells
            .iter()
            .filter(|cell| {
                let (lx, ly, lz) = local_cell(cell.world);
                assembled.get(lx, ly, lz) != legacy.get(lx, ly, lz)
            })
            .count();
        assert!(
            differing > 0,
            "the negative case is only meaningful if the accepted plan rewrites cells"
        );
    }

    /// The rollover dispatch site must reuse the installed catalog: a manager
    /// with a Summer village chunk keeps every plan cell after the wave. If the
    /// rollover forgot the catalog, winter would regenerate plain terrain and
    /// the cells would vanish.
    #[test]
    fn season_rollover_regenerates_village_cells() {
        let _heavy = lock_heavy_streaming();
        const WEEK: std::time::Duration = std::time::Duration::from_millis(2);

        let catalog = Arc::new(checked_in_village_catalog());
        let plan = seed_14_village(&catalog);
        let spawn = find_spawn_column(VILLAGE_MANAGER_SEED);
        let pos = first_village_chunk(&plan);
        let plan_cells = plan.cells_for_chunk(pos);
        assert!(!plan_cells.is_empty());

        let summer_ctx = gen_context(&[], Some(catalog.as_ref()), Some(spawn), None);
        let summer_chunk =
            generate_chunk_with_context(pos, VILLAGE_MANAGER_SEED, Season::Summer, &summer_ctx);
        for cell in &plan_cells {
            let (lx, ly, lz) = local_cell(cell.world);
            assert_eq!(summer_chunk.get(lx, ly, lz), BlockId::from_raw(cell.block));
        }

        let mut mgr =
            WorldManager::with_seed_and_edits(2, VILLAGE_MANAGER_SEED, ChunkEditMap::default());
        mgr.set_village_catalog(Arc::clone(&catalog), spawn);
        mgr.insert_chunk_for_test(pos, summer_chunk);

        let mut calls = 0usize;
        while mgr.generation_season() != Season::Winter && calls < 256 {
            mgr.update_streaming(pos, Season::Winter);
            calls += 1;
            std::thread::sleep(WEEK);
        }
        assert_eq!(
            mgr.generation_season(),
            Season::Winter,
            "the rollover wave must settle on Winter ({calls} calls)"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while mgr.pending_gen.contains(&pos) && std::time::Instant::now() < deadline {
            mgr.update_streaming(pos, Season::Winter);
            std::thread::sleep(WEEK);
        }
        assert!(
            !mgr.pending_gen.contains(&pos),
            "the seasonal replacement for {pos:?} never arrived"
        );

        let swapped = mgr
            .chunks
            .get(&pos)
            .expect("the seasonal replacement must stay resident");
        for cell in &plan_cells {
            let (lx, ly, lz) = local_cell(cell.world);
            assert_eq!(
                swapped.get(lx, ly, lz),
                BlockId::from_raw(cell.block),
                "season rollover erased village cell {:?}",
                cell.world
            );
        }
    }

    /// A catalog-less context (even with a spawn column) must reproduce the
    /// legacy generator exactly, so pre-M015 worlds keep their pinned bytes.
    #[test]
    fn none_catalog_generation_is_byte_identical_to_the_legacy_seam() {
        let spawn = find_spawn_column(VILLAGE_MANAGER_SEED);
        let ctx = gen_context(&[], None, Some(spawn), None);
        for pos in [
            ChunkPos::new(-6, 0, 3),
            ChunkPos::new(0, 0, 0),
            ChunkPos::new(2, -1, 4),
        ] {
            let via_ctx =
                generate_chunk_with_context(pos, VILLAGE_MANAGER_SEED, Season::Winter, &ctx);
            let legacy = generate_chunk_seeded(pos, VILLAGE_MANAGER_SEED, Season::Winter);
            assert_chunks_identical(&via_ctx, &legacy, "catalog-less context");
        }
    }

    #[test]
    fn render_distance_clamps_to_4_through_64() {
        assert_eq!(WorldManager::new(0).render_distance(), 4);
        assert_eq!(WorldManager::new(64).render_distance(), 64);
        assert_eq!(WorldManager::new(900).render_distance(), 64);

        let mut mgr = WorldManager::new(16);
        mgr.set_render_distance(64);
        assert_eq!(mgr.render_distance(), 64);
        mgr.set_render_distance(900);
        assert_eq!(mgr.render_distance(), 64);
        mgr.set_render_distance(1);
        assert_eq!(mgr.render_distance(), 4);
    }
}
