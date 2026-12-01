//! The turnable view (optional): the world seen from any of the four
//! sides, turning smoothly from one to the next.
//!
//! The original graphics show everything from one side only, so turned
//! views are made up in a mixed way:
//!
//! - walls, buildings and the ground become blocks of little cubes (the
//!   item's bounding box), each cube coloured with the pixel it falls on
//!   in the original picture;
//! - things whose picture is not like a box (trees, bushes, rocks,
//!   lanterns) stay flat pictures standing upright, facing the viewer;
//! - people and creatures show their picture for the turned direction.
//!
//! Seen from the original side (no turn) the game draws as always
//! (view.rs); this renderer is only used while the view is turned.

use crate::hash::HashMap;
use crate::map::{Item, FLG_FLIPPED, FLG_INVISIBLE};
use crate::palette::Palette;
use crate::shape::{Frame, Shape, ShapeInfo, Shapes, TRANSPARENT};
use crate::view::{Painted, Surface};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Size of a cube in world units (x and y; z). One unit of height is one
/// pixel row of the picture: with taller cubes every other row of a wall's
/// face would be lost, and its stones turn into streaks.
const XY: i32 = 4;
const Z: i32 = 1;
/// Things other than walls make cubes only when their box covers at
/// least this share of their picture ...
const MIN_COVER: f32 = 0.9;
/// ... and at least this share of the box outline is drawn.
const MIN_FILL: f32 = 0.85;
/// How long a quarter turn takes.
const TURN_TIME: Duration = Duration::from_millis(450);
/// Seeing through: what stands high in front of the Avatar (a wall, a
/// rock face; turned, the sides the original showed from behind come to
/// the front) leaves a round hole of this radius (pixels) around him; in
/// the outer part of it every other pixel (a soft edge).
const HOLE: f32 = 52.0;
const HOLE_SOFT: f32 = 38.0;
/// The hole only opens while this share of the Avatar's figure is hidden
/// by what it would cut away (not round him wherever he walks past a
/// building), and closes again below the second share.
const HOLE_OPEN: f32 = 0.3;
const HOLE_CLOSE: f32 = 0.15;
/// How much the hole opens or closes per picture (softly, in about a
/// fifth of a second).
const HOLE_STEP: f32 = 0.08;

/// A cube of an item, relative to the item's position (the far corner of
/// its box, at its bottom).
#[derive(Clone, Copy)]
struct Cube {
    dx: i16,
    dy: i16,
    dz: i16,
    colour: u8,
}

enum Model {
    /// The cubes on the outside of the item's box.
    Cubes(Vec<Cube>),
    /// A flat picture standing upright through the middle of the box;
    /// `offset`: where the picture's anchor is relative to the middle of
    /// the box's bottom, on screen.
    /// `middle`: the average column of its drawn pixels, relative to the
    /// anchor (where its bulk is, sideways).
    Upright { offset: (i32, i32), middle: f32 },
}

/// Where the view is looking from and how it is turned.
#[derive(Clone, Copy)]
pub struct Xform {
    /// The world point in the middle of the view.
    pub cam: (i32, i32, i32),
    /// Turn in degrees (0: as in the original).
    pub angle: f32,
    pub size: (i32, i32),
}

impl Xform {
    fn turned(&self) -> bool {
        self.angle != 0.0
    }

    fn sin_cos(&self) -> (f32, f32) {
        self.angle.to_radians().sin_cos()
    }

    /// Where the view's top left corner is in the untransformed picture
    /// (as view.rs places it).
    fn corner(&self) -> (i32, i32) {
        let (cx, cy, cz) = self.cam;
        (crate::sorter::figure_sx(cx, cy) - self.size.0 / 2, crate::sorter::figure_sy(cx, cy, cz) - self.size.1 / 2)
    }

    /// World position to view position.
    pub fn to_screen(&self, x: i32, y: i32, z: i32) -> (i32, i32) {
        if !self.turned() {
            // the usual isometric projection, rounded as view.rs draws: the
            // view's corner as the camera (sorter::figure_sx), things by
            // their x and y apart (with (x - y) / 4 rounded towards zero
            // the mapping was a pixel off whenever the camera stood at
            // x < y, and changed with every step of the gliding camera: the
            // shadows of the lights trembled)
            let (ox, oy) = self.corner();
            return (x.div_euclid(4) - y.div_euclid(4) - ox, x.div_euclid(8) + y.div_euclid(8) - z - oy);
        }
        let (sx, sy) = self.projected(x as f64, y as f64, z as f64);
        let (ox, oy) = self.origin();
        ((sx - ox).floor() as i32, (sy - oy).floor() as i32)
    }

    /// The world position (x, y) at height `z` seen at a view position.
    pub fn to_world(&self, sx: i32, sy: i32, z: i32) -> (i32, i32) {
        if !self.turned() {
            let (ox, oy) = self.corner();
            let (ax, ay) = (sx + ox, sy + oy);
            return (2 * ax + 4 * (ay + z), 4 * (ay + z) - 2 * ax);
        }
        let (ox, oy) = self.origin();
        let (u, v) = (sx as f64 + ox, sy as f64 + oy + z as f64);
        let (rx, ry) = (2.0 * u + 4.0 * v, 4.0 * v - 2.0 * u);
        let (s, c) = self.angle.to_radians().sin_cos();
        let (s, c) = (s as f64, c as f64);
        // the inverse turn
        ((c * rx + s * ry).round() as i32, (-s * rx + c * ry).round() as i32)
    }

    /// Where a world point lands, turned, before the view is moved into
    /// place (in pixels, about the world's origin).
    fn projected(&self, x: f64, y: f64, z: f64) -> (f64, f64) {
        let (s, c) = self.angle.to_radians().sin_cos();
        let (s, c) = (s as f64, c as f64);
        let (rx, ry) = (c * x - s * y, s * x + c * y);
        ((rx - ry) / 4.0, (rx + ry) / 8.0 - z)
    }

    /// The shift that puts the camera point in the middle of the view: a
    /// whole number of pixels, so that while the view scrolls every
    /// little cube keeps its place in the pixel grid (else they would
    /// shimmer, each rounding to a pixel at another moment).
    fn origin(&self) -> (f64, f64) {
        let (cx, cy, cz) = self.cam;
        let (sx, sy) = self.projected(cx as f64, cy as f64, cz as f64);
        (sx.floor() - (self.size.0 / 2) as f64, sy.floor() - (self.size.1 / 2) as f64)
    }

    /// The nearest quarter turn (0..=3).
    pub fn quarter(&self) -> i32 {
        (self.angle / 90.0).round().rem_euclid(4.0) as i32
    }
}

/// The offsets at distance `r` around a point (r = 0: the point itself).
fn ring(r: i32) -> Vec<(i32, i32)> {
    if r == 0 {
        return vec![(0, 0)];
    }
    (-r..=r).flat_map(|a| (-r..=r).map(move |b| (a, b))).filter(|&(a, b)| a.abs().max(b.abs()) == r).collect()
}

#[derive(Default)]
pub struct TurnView {
    models: HashMap<(u32, u32, bool), Rc<Model>>,
    /// Per shape: its frames are the thing seen from eight directions (see `turns_with_view`).
    directions: HashMap<u32, bool>,
    /// Quarter turns the view is turned to (0..=3).
    pub target: i32,
    /// The turn under way: from which angle, since when.
    anim: Option<(f32, Instant)>,
    /// For tests: an angle held fixed.
    pub fixed: Option<f32>,
    /// Per pixel of the last picture: depth and the item drawn there
    /// (index into the map's items + 1), and the one behind it.
    depth: Vec<f32>,
    ids: Vec<u32>,
    behind: Vec<u32>,
    width: i32,
    /// Seeing through: how far the hole round the Avatar is open (0..=1),
    /// and whether it is opening.
    hole_open: f32,
    hole_wanted: bool,
    /// Sloped roofs made whole (see `roofs`), by their pieces; and per
    /// shape and frame whether it is a piece of one.
    roof_models: HashMap<u64, Rc<Model>>,
    roof_piece: HashMap<(u32, u32), bool>,
    /// Per piece (number and place): whether a room lies under it.
    roof_hollow: HashMap<(u16, i32, i32, i32), bool>,
    /// The cubes of the models as last put on screen (see `Placed`).
    placed: Placed,
    /// Floor blocks without the sides another block of the same height
    /// lies against (by model and the sides: +x, -x, +y, -y).
    inner: HashMap<(*const Model, u8), (Rc<Model>, Rc<Model>)>,
}

/// The cubes of each model on screen relative to the item (x, y, depth,
/// colour), sorted by rows, with the rows they reach: the same for every
/// picture at one angle and palette, so kept from one to the next (the
/// model is kept with them, so that its place in memory is not reused).
#[derive(Default)]
struct Placed {
    key: (u32, u64),
    models: HashMap<(*const Model, bool), (Rc<Model>, PlacedCubes)>,
}

type PlacedCubes = std::sync::Arc<(Vec<(f32, f32, f32, u32)>, (f32, f32), (f32, f32, f32), bool)>;

/// What the turned renderer needs to know about the scene.
pub struct Scene<'a> {
    pub items: &'a [Item],
    pub infos: &'a [ShapeInfo],
    pub pal: &'a Palette,
    pub z_limit: Option<i32>,
    pub show_editor_items: bool,
    /// An item to leave out (0: none).
    pub hide: u16,
    /// The picture (frame, flipped) of a person seen from the turned side.
    pub person_frame: &'a dyn Fn(&Item, i32) -> (u32, bool),
    /// The weapon in the Avatar's hand: (item index, shape, frame, dx, dy).
    pub overlay: Option<(usize, u32, u32, i32, i32)>,
    /// Seeing through to the Avatar (his item index): what stands high
    /// in front of him is cut away round him.
    pub see_through: Option<usize>,
    /// The Avatar's outline is shown where he is hidden (option): then
    /// the landscape is not cut away (see `DrawList::ground`).
    pub outline: bool,
    /// He is under the open sky (not in a cave, dungeon or cellar).
    pub sky: bool,
}

impl TurnView {
    /// The angle to draw with now, in degrees.
    pub fn angle(&self) -> f32 {
        if let Some(a) = self.fixed {
            return a;
        }
        let target = 90.0 * self.target as f32;
        match self.anim {
            Some((from, start)) => {
                let t = (start.elapsed().as_secs_f32() / TURN_TIME.as_secs_f32()).min(1.0);
                // gently in and out
                let e = t * t * (3.0 - 2.0 * t);
                from + (target - from) * e
            }
            None => target,
        }
    }

    pub fn turning(&self) -> bool {
        self.anim.is_some_and(|(_, start)| start.elapsed() < TURN_TIME)
    }

    /// Ends a finished turn (the angle then stays at a quarter).
    pub fn settle(&mut self) {
        if self.anim.is_some() && !self.turning() {
            self.anim = None;
            self.target = self.target.rem_euclid(4);
        }
    }

    /// Starts turning the view by a quarter: +1 clockwise, -1 the other way.
    pub fn turn(&mut self, by: i32) {
        let now = self.angle();
        self.target += by;
        self.anim = Some((now, Instant::now()));
    }

    /// The Avatar's pictures changed (option "show armour"): what was built from them is stale.
    pub fn forget_models(&mut self) {
        self.models.retain(|k, _| k.0 != crate::outfit::AVATAR_SHAPE);
        self.roof_models.clear();
        self.roof_hollow.clear();
        self.placed.models.clear();
        self.inner.clear();
    }

    /// Back to the original side at once.
    pub fn reset(&mut self) {
        self.target = 0;
        self.anim = None;
    }

    /// The item drawn at a view position in the last turned picture
    /// (index into the map's items), the first one other than `skip`.
    pub fn pick(&self, x: i32, y: i32, skip: Option<usize>) -> Option<usize> {
        if x < 0 || y < 0 || x >= self.width || self.width == 0 {
            return None;
        }
        let p = (y * self.width + x) as usize;
        let top = (*self.ids.get(p)? as usize).checked_sub(1);
        match top {
            Some(i) if Some(i) == skip => (*self.behind.get(p)? as usize).checked_sub(1),
            other => other,
        }
    }

    /// Middle of the pixels an item covers in the last turned picture.
    pub fn drawn_centre(&self, index: usize) -> Option<(i32, i32)> {
        let want = index as u32 + 1;
        let (mut sx, mut sy, mut n) = (0i64, 0i64, 0i64);
        for (p, &id) in self.ids.iter().enumerate() {
            if id == want {
                sx += p as i64 % self.width as i64;
                sy += p as i64 / self.width as i64;
                n += 1;
            }
        }
        (n > 0).then(|| ((sx / n) as i32, (sy / n) as i32))
    }

    /// Which item each pixel of the last turned picture shows (index + 1).
    pub fn ids(&self) -> &[u32] {
        &self.ids
    }

    fn model(&mut self, shapes: &mut Shapes, info: &ShapeInfo, shape: u32, frame: u32, flipped: bool) -> Option<Rc<Model>> {
        let key = (shape, frame, flipped);
        if let Some(m) = self.models.get(&key) {
            return Some(m.clone());
        }
        let s = shapes.get(shape)?;
        let f = &s.frames[stand_in(&s, frame as usize, info)?];
        let (xd, yd, zd) = info.footpad(flipped);
        // The ground pictures leave their edges out (the next tile covers
        // them): there the nearest drawn pixel is used.
        let reach = if zd == 0 || info.land { 3 } else { 0 };
        // Bones and rubble on the floor are painted with black between
        // the pieces; as cubes that black became a dark slab on the floor
        // when turned. There it is left out: the floor shows through.
        let debris = info.land && !info.occl && !info.roof && zd > 0 && zd <= 8 && black_between(f);
        let (grid, covered) = Grid::sample(f, flipped, (xd, yd, zd), reach, debris);
        let opaque = f.pixels.iter().filter(|&&c| c != TRANSPARENT).count().max(1) as f32;
        let hit = f.pixels.iter().zip(&covered).filter(|(&c, &cov)| c != TRANSPARENT && cov).count() as f32;
        let inside = covered.iter().filter(|&&c| c).count().max(1) as f32;
        // Walls are marked as hiding what is behind them; they and the
        // ground make good cubes, anything else only if it fills its box.
        let boxy = hit >= MIN_COVER * opaque && hit >= MIN_FILL * inside;
        if crate::debug::env().models {
            eprintln!("model shape {shape} frame {frame} box {xd}x{yd}x{zd} cover {:.2} fill {:.2} occl {} land {} solid {}",
                      hit / opaque, hit / inside, info.occl, info.land, info.solid);
        }
        // Furniture one can put things on (tables, benches, beds) lies
        // within its box, legs and all: as cubes it keeps its shape and
        // place when turned. (Trees are much higher; a mushroom cap
        // reaches far beyond its box.)
        let furniture = info.land && zd <= 24 && hit >= MIN_COVER * opaque;
        let model = if info.occl || zd == 0 || (info.land && zd <= 8) || furniture || boxy {
            grid.cubes(xd, yd, info.land)
        } else {
            upright_model(f, flipped, xd, yd)
        };
        let m = Rc::new(model);
        self.models.insert(key, m.clone());
        Some(m)
    }

    /// Whether the frames of a shape are one thing seen from eight
    /// directions, one after the other (chairs): eight frames, where each
    /// of 1, 2, 3 is 7, 6, 5 mirrored (seen from the other side).
    pub fn turns_with_view(&mut self, shapes: &mut Shapes, shape: u32) -> bool {
        if let Some(&d) = self.directions.get(&shape) {
            return d;
        }
        let d = shapes.get(shape).is_some_and(|s| {
            s.frames.len() == 8
                && (1..4).all(|k| {
                    let (a, b) = (&s.frames[k], &s.frames[8 - k]);
                    if a.width != b.width || a.height != b.height || a.width == 0 {
                        return false;
                    }
                    // the drawn pixels of the one and of the other mirrored, and
                    // how many of them have the same colour (variants of a thing
                    // with the same outline, a floor tile, differ in colour)
                    let (mut both, mut either, mut same) = (0, 0, 0);
                    for row in 0..a.height {
                        for col in 0..a.width {
                            let ca = a.pixels[(row * a.width + col) as usize];
                            let cb = b.pixels[(row * b.width + b.width - 1 - col) as usize];
                            let (pa, pb) = (ca != TRANSPARENT, cb != TRANSPARENT);
                            both += (pa && pb) as i32;
                            either += (pa || pb) as i32;
                            same += (pa && ca == cb) as i32;
                        }
                    }
                    either > 0 && both * 10 >= either * 8 && same * 10 >= both * 6
                })
        });
        self.directions.insert(shape, d);
        d
    }

    /// The frame of a thing drawn in eight directions seen with the view
    /// turned by `quarter` (None for other things). A mirrored frame is
    /// the one for the mirrored direction.
    fn turned_frame(&mut self, shapes: &mut Shapes, shape: u32, frame: u32, flipped: bool, quarter: i32) -> Option<u32> {
        if frame >= 8 || !self.turns_with_view(shapes, shape) {
            return None;
        }
        let f = if flipped { (8 - frame as i32) % 8 } else { frame as i32 };
        Some((f + 2 * quarter).rem_euclid(8) as u32)
    }

    /// Draws the world turned by `xf.angle`. Returns what was drawn.
    pub fn render(&mut self, surf: &mut Surface, xf: &Xform, scene: &Scene, shapes: &mut Shapes) -> Vec<Painted> {
        let (w, h) = (surf.width, surf.height);
        let n = (w * h) as usize;
        surf.pixels.fill(0);
        self.depth.clear();
        self.depth.resize(n, f32::MIN);
        self.ids.clear();
        self.ids.resize(n, 0);
        self.behind.clear();
        self.behind.resize(n, 0);
        self.width = w;
        let proj = Projection::new(xf);
        let quarter = xf.quarter();
        // a cube covers 2 x 3 pixels seen straight, 3 x 3 at a slant
        let slant = (xf.angle / 90.0).fract().abs() > 0.01;

        // 1. what is to be drawn, with its model
        let drawn = self.visible(&proj, scene, shapes, (w, h));

        // 2. the cubes of every model once on screen (relative to the
        // item), the pictures of the upright things; the list of jobs
        let mut list = DrawList::default();
        let pal_sum = scene.pal.colors.iter().enumerate().fold(0u64, |a, (i, &c)| a.wrapping_mul(31).wrapping_add(c as u64 ^ i as u64));
        let placed_key = (xf.angle.to_bits(), pal_sum);
        if self.placed.key != placed_key || self.placed.models.len() > 3000 {
            self.placed = Placed { key: placed_key, models: HashMap::default() };
        }
        // In caves and dungeons what stands in front of him is the rock
        // itself: a round hole in it looked wrong; the outline shows him.
        let see_through = scene.see_through.filter(|_| scene.sky || !scene.outline);
        if let Some(av) = see_through.and_then(|i| scene.items.get(i)).filter(|av| av.in_world()) {
            let (ax, ay, _) = proj.point(av.x, av.y, av.z);
            // (the middle of the body; a little nearer than his middle on
            // the ground, so that what stands right at his front edge stays)
            list.hole = Some((ax, ay - 20.0));
            list.near = proj.ground(av.x - 16, av.y - 16) + 24.0;
            list.floor = av.z;
            for (index, it, info, _) in drawn.iter().filter(|_| scene.outline) {
                let zd = info.footpad(it.flags & FLG_FLIPPED != 0).2;
                if info.land && !info.roof && zd <= 8 && it.z + zd > av.z + 32 && !self.over_room(scene, it, info) {
                    list.ground.insert(*index);
                }
            }
        }
        let ceilings = ceilings(&drawn);
        let roofs = self.roofs(scene, &drawn, shapes, (w, h));
        // the tops of the trees hang on their trunks; with the outline on,
        // the trees are not cut away round the Avatar (he shows through)
        let crowns = tree_tops(shapes, &drawn);
        if scene.outline {
            for (&crown, &(trunk, ..)) in &crowns {
                list.ground.insert(crown);
                list.ground.insert(trunk);
            }
        }
        // Floor blocks side by side: the sides they lie against each other
        // with are never seen (about half the cubes of the floor).
        let slab = |it: &Item, info: &ShapeInfo, model: &Option<Rc<Model>>| {
            let (xd, yd, zd) = info.footpad(it.flags & FLG_FLIPPED != 0);
            (info.land && !info.translucent && zd <= 8 && matches!(model.as_deref(), Some(Model::Cubes(..)))).then_some((xd, yd, zd))
        };
        let slabs: crate::hash::HashSet<(i32, i32, i32, i32, i32)> =
            drawn.iter().filter_map(|(_, it, info, m)| slab(it, info, m).map(|(xd, yd, zd)| (it.x, it.y, it.z + zd, xd, yd))).collect();
        for (index, it, info, model) in drawn {
            // a sloped roof: drawn whole with its first piece
            let model = match roofs.get(&index) {
                Some(Some(whole)) => Some(whole.clone()),
                Some(None) => continue,
                None => model,
            };
            let model = match (slab(&it, &info, &model), model) {
                (Some((xd, yd, zd)), Some(m)) => {
                    let top = it.z + zd;
                    let has = |x: i32, y: i32| slabs.contains(&(x, y, top, xd, yd));
                    let sides = (has(it.x + xd, it.y) as u8) | (has(it.x - xd, it.y) as u8) << 1 | (has(it.x, it.y + yd) as u8) << 2 | (has(it.x, it.y - yd) as u8) << 3;
                    Some(if sides == 0 { m } else { self.inner_model(&m, sides, xd, yd) })
                }
                (_, model) => model,
            };
            if let Some(&(_, trunk, tinfo)) = crowns.get(&index) {
                self.add_crown(&mut list, shapes, &proj, quarter, index, &it, &info, &trunk, &tinfo);
                continue;
            }
            match model.as_ref() {
                Some(m) if matches!(**m, Model::Cubes(..)) => list.add_cubes(m, index, &it, &info, scene.pal, &proj, &mut self.placed),
                _ => {
                    let top = ceilings.get(&index).map_or(i32::MAX, |&c| c - it.z);
                    self.add_board(&mut list, shapes, scene, &proj, quarter, index, &it, &info, model.as_deref(), top)
                }
            }
        }
        if crate::debug::env().trace {
            let cubes: usize = list.jobs.iter().map(|j| match j { Job::Cubes { slot, .. } => list.cubes[*slot].0.len(), _ => 0 }).sum();
            let cut = list.jobs.iter().filter(|j| matches!(j, Job::Cubes { cut: true, .. })).count();
            eprintln!("turned picture: {} items, {cubes} cubes, {} models cached, {cut} cut away round {:?}", list.painted.len(), self.models.len(), list.hole);
        }

        // 3. drawn in bands of rows, one per processor core; the hole as
        // far as it is open
        let av_id = scene.see_through.map_or(0, |i| i as u32 + 1);
        let hole = list.hole.filter(|_| self.hole_open > 0.0).map(|(x, y)| (x, y, self.hole_open));
        let (seen, hidden, blocked) = self.paint_bands(surf, &list, scene.pal, slant, hole, av_id);
        // open the hole while enough of the Avatar is hidden by what it cuts
        // away, close it when he is in sight anyway - or when more of him
        // stays hidden in it than it brings to light (behind the raised
        // ground of the palace: his outline shows him there)
        let share = if seen > 0 { hidden as f32 / seen as f32 } else { 0.0 };
        if list.hole.is_none() || share < HOLE_CLOSE || blocked > hidden {
            self.hole_wanted = false;
        } else if share >= HOLE_OPEN {
            self.hole_wanted = true;
        }
        self.hole_open = (self.hole_open + if self.hole_wanted { HOLE_STEP } else { -HOLE_STEP }).clamp(0.0, 1.0);
        if crate::debug::env().trace {
            eprintln!("seeing through: {hidden} of {seen} pixels of the Avatar hidden ({blocked} hidden anyway), hole {:.2}", self.hole_open);
        }
        // (people are not mirrored into the gaps)
        let person = |id: u32| scene.items.get(id as usize - 1).is_some_and(|it| it.is_actor());
        fill_gaps(surf, &self.ids, &person);
        list.painted
    }

    /// The items near enough to the view to be drawn, with their models
    /// (None for people and creatures).
    fn visible(&mut self, proj: &Projection, scene: &Scene, shapes: &mut Shapes, (w, h): (i32, i32)) -> Vec<(usize, Item, ShapeInfo, Option<Rc<Model>>)> {
        let (cx, cy, _) = proj.xf.cam;
        let reach = 2 * w + 4 * h + 2048;
        let mut drawn = Vec::new();
        for (index, it) in scene.items.iter().enumerate() {
            if !it.in_world() || (scene.hide != 0 && it.id == scene.hide) || (it.x - cx).abs() > reach || (it.y - cy).abs() > reach {
                continue;
            }
            let Some(info) = scene.infos.get(it.shape as usize).copied() else { continue };
            if (info.editor && !scene.show_editor_items) || (it.flags & FLG_INVISIBLE != 0 && it.id != 1) {
                continue;
            }
            if scene.z_limit.is_some_and(|limit| it.z >= limit && !info.draw) {
                continue;
            }
            let flipped = it.flags & FLG_FLIPPED != 0;
            let model = if it.is_actor() {
                None
            } else {
                match self.model(shapes, &info, it.shape, it.frame, flipped) {
                    Some(m) => Some(m),
                    None => continue,
                }
            };
            // how far the item can reach from its position on screen
            let (ax, ay, _) = proj.point(it.x, it.y, it.z);
            let (xd, yd, zd) = info.footpad(flipped);
            let cubes = matches!(model.as_deref(), Some(Model::Cubes(..)));
            let margin = ((xd + yd) / 4 + zd + 64) as f32 + if cubes { 0.0 } else { 160.0 };
            if ax < -margin || ax > w as f32 + margin || ay < -margin || ay > h as f32 + margin {
                continue;
            }
            drawn.push((index, *it, info, model));
        }
        drawn
    }

    /// Adds an upright thing (a person, a tree, a lamp) to the draw list:
    /// people turn with the view, everything else is mirrored every other
    /// quarter turn.
    fn add_board(&mut self, list: &mut DrawList, shapes: &mut Shapes, scene: &Scene, proj: &Projection, quarter: i32, index: usize, it: &Item, info: &ShapeInfo, model: Option<&Model>, top: i32) {
        let id = index as u32 + 1;
        let flipped = it.flags & FLG_FLIPPED != 0;
        let (frame, mirror) = if it.is_actor() {
            (scene.person_frame)(it, quarter)
        } else if let Some(f) = self.turned_frame(shapes, it.shape, it.frame, flipped, quarter) {
            (f, false)
        } else {
            (it.frame, flipped ^ (quarter % 2 == 1))
        };
        let (xd, yd, _) = info.footpad(flipped);
        let (offset, middle) = match model {
            Some(Model::Upright { offset, middle }) => (*offset, Some(*middle)),
            _ => (board_offset(xd, yd), None),
        };
        // Where the bulk of the picture is in the world: beside the
        // middle of the box by as much as it is beside it on screen
        // (a lamp hanging on a wall). That point turns with the world.
        let side = middle.map_or(0, |m| (offset.0 as f32 + m).round() as i32);
        let (px, py) = (it.x - xd / 2 + 2 * side, it.y - yd / 2 - 2 * side);
        let (fx, fy, _) = proj.point(px, py, it.z);
        // The board stands as near as the front of the box: the
        // ground in front of the middle must not hide the feet.
        let base = [(0, 0), (xd, 0), (0, yd), (xd, yd)]
            .iter()
            .map(|&(a, b)| proj.point(it.x - a, it.y - b, it.z).2)
            .fold(f32::MIN, f32::max);
        // The picture's bulk goes on that point; mirrored (every other
        // quarter turn) about it, so that the thing keeps its place.
        let ox = match middle {
            Some(m) if quarter % 2 == 1 => (fx + m).round() as i32 + 1,
            Some(m) => (fx - m).round() as i32,
            None => fx.round() as i32 + offset.0,
        };
        let oy = fy.round() as i32 + offset.1;
        let foot = fy.round() as i32;
        let Some(shape) = shapes.get(it.shape) else { return };
        let Some(pic) = stand_in(&shape, frame as usize, info) else { return };
        if scene.see_through == Some(index) {
            let f = &shape.frames[pic];
            let x0 = if mirror { ox + f.xoff - f.width } else { ox - f.xoff };
            list.av_rect = Some((x0, oy - f.yoff, x0 + f.width, oy - f.yoff + f.height));
        }
        list.boards.push((shape, pic));
        let cut = list.cut_away(index, it, info, proj);
        list.jobs.push(Job::Board { pic: list.boards.len() - 1, ox, oy, mirror, base, foot, top, bias: 0.0, id, trans: info.translucent, cut });
        // the weapon in the Avatar's hand, just in front of him
        if let Some((_, oshape, oframe, odx, ody)) = scene.overlay.filter(|o| o.0 == index) {
            if let Some(os) = shapes.get(oshape) {
                if os.frames.get(oframe as usize).is_some() {
                    list.boards.push((os, oframe as usize));
                    list.jobs.push(Job::Board { pic: list.boards.len() - 1, ox: ox + odx, oy: oy + ody, mirror: false, base, foot, top, bias: 1.0, id, trans: false, cut: false });
                }
            }
        }
        list.painted.push(Painted { index, sx: ox, sy: oy, shape: it.shape, frame, flipped: mirror });
    }

    /// Carries out the draw list, in bands of rows drawn side by side.
    /// Returns how many pixels of the Avatar's figure (`av_id`) there are
    /// and how many of them things cut away for seeing through stand in
    /// front of (whether the hole is open or not).
    fn paint_bands(&mut self, surf: &mut Surface, list: &DrawList, pal: &Palette, slant: bool, hole: Option<(f32, f32, f32)>, av_id: u32) -> (usize, usize, usize) {
        let (w, h) = (surf.width, surf.height);
        let frames: Vec<&Frame> = list.boards.iter().map(|(s, f)| &s.frames[*f]).collect();
        let cores = crate::pool::cores() as i32;
        let band = ((h + cores - 1) / cores).max(1);
        let chunk = (band * w) as usize;
        // only plain data goes to the workers (the list also holds Rc's)
        let (frames, jobs, cubes) = (&frames, &list.jobs[..], &list.cubes[..]);
        let Self { depth, ids, behind, .. } = self;
        let parts: Vec<_> = surf.pixels.chunks_mut(chunk).zip(depth.chunks_mut(chunk)).zip(ids.chunks_mut(chunk)).zip(behind.chunks_mut(chunk)).collect();
        let (seen, hidden, blocked) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        // (measured only where his picture is, and only if anything may be
        // cut away at all: every pixel drawn would pass by it)
        // the solid things nearest first: then much of what lies behind is
        // found hidden as a whole and left out (floors under a roof)
        let all: Vec<usize> = (0..jobs.len()).collect();
        let mut near_first = all.clone();
        let near = |j: &Job| match *j {
            Job::Cubes { slot, ad, .. } => ad + cubes[slot].2 .2,
            Job::Board { base, .. } => base + 10_000.0,
        };
        near_first.sort_by(|&a, &b| near(&jobs[b]).total_cmp(&near(&jobs[a])));
        let any_cut = jobs.iter().any(|j| matches!(j, Job::Cubes { cut: true, .. } | Job::Board { cut: true, .. }));
        let rect = list.av_rect.filter(|_| any_cut && av_id != 0);
        crate::pool::each(parts, |b, (((pixels, depth), ids), behind)| {
            let y0 = b as i32 * band;
            let y1 = (y0 + band).min(h);
            let mixed = vec![0; pixels.len()];
            let rect = rect.map(|(x0, ry0, x1, ry1)| (x0.max(0), ry0.max(y0), x1.min(w), ry1.min(y1))).filter(|r| r.0 < r.2 && r.1 < r.3).unwrap_or((0, 0, 0, 0));
            let area = ((rect.2 - rect.0) * (rect.3 - rect.1)) as usize;
            let (cut_depth, av_depth, kept_depth) = (vec![f32::MIN; area], vec![f32::MIN; area], vec![f32::MIN; area]);
            let mut band = Band { y0, y1, w, pixels, depth, ids, behind, mixed, rect, cut_depth, av_depth, kept_depth, cutting: false, av_id, colours: &pal.colors, xform: &pal.xform };
            // Translucent things (the glow of a lamp on the floor) go over
            // what is drawn, once all the solid things are there.
            for pass_trans in [false, true] {
                let order: &[usize] = if pass_trans { &all } else { &near_first };
                for job in order.iter().map(|&i| &jobs[i]).filter(|j| j.translucent() == pass_trans) {
                    match *job {
                        Job::Cubes { slot, ax, ay, ad, id, trans, cut } => {
                            // all of it behind what is already there: left out
                            // (not where the Avatar is: there it counts for
                            // seeing through, hidden or not)
                            let (left, right, nearest) = cubes[slot].2;
                            let (lo, hi) = cubes[slot].1;
                            let area = (ax + left, ay + lo, ax + right, ay + hi);
                            if !trans && !cut && !band.near_avatar(area) && band.hidden(area, ad + nearest) {
                                continue;
                            }
                            band.cubes(&cubes[slot].0, cubes[slot].3, cubes[slot].1, (ax, ay, ad), id, trans, slant, cut, hole)
                        }
                        Job::Board { pic, ox, oy, mirror, base, foot, top, bias, id, trans, cut } => band.board(frames[pic], (ox, oy), mirror, base, foot, top, bias, id, trans, cut, hole),
                    }
                }
            }
            // (only what the hole would bring to light: not where something
            // that stays, a roof reaching back behind him, hides him too)
            let figure = band.av_depth.iter().filter(|&&d| d > f32::MIN);
            let covered = band.av_depth.iter().zip(&band.cut_depth).zip(&band.kept_depth).filter(|&((&a, &c), &k)| a > f32::MIN && c > a && k <= a);
            // (and what stays hidden in the hole: something kept in front)
            let kept = band.av_depth.iter().zip(&band.cut_depth).zip(&band.kept_depth).filter(|&((&a, &c), &k)| a > f32::MIN && c > a && k > a);
            seen.fetch_add(figure.count(), std::sync::atomic::Ordering::Relaxed);
            hidden.fetch_add(covered.count(), std::sync::atomic::Ordering::Relaxed);
            blocked.fetch_add(kept.count(), std::sync::atomic::Ordering::Relaxed);
        });
        (seen.into_inner(), hidden.into_inner(), blocked.into_inner())
    }
}

/// The cubes filling an item's box, each with the colour of the pixel of
/// its picture it falls on (None: nothing drawn there).
struct Grid {
    nx: i32,
    ny: i32,
    nz: i32,
    cells: Vec<Option<u8>>,
}

impl Grid {
    /// Samples a frame for a box of size `(xd, yd, zd)`; also returns
    /// which of the frame's pixels the cubes cover. `reach`: how far
    /// around a cube's pixel to look for a drawn one.
    fn sample(f: &Frame, flipped: bool, (xd, yd, zd): (i32, i32, i32), reach: i32, no_black: bool) -> (Grid, Vec<bool>) {
        let mut covered = vec![false; (f.width * f.height).max(0) as usize];
        let (nx, ny, nz) = ((xd / XY).max(1), (yd / XY).max(1), (zd / Z).max(1));
        let mut grid = Grid { nx, ny, nz, cells: vec![None; (nx * ny * nz) as usize] };
        // where to look for a drawn pixel around the middle of a cube,
        // nearest first (worked out once: for every cube it took longer
        // than the rest of its work)
        let around: Vec<(i32, i32)> = (0..=reach).flat_map(ring).collect();
        for kz in 0..nz {
            for ky in 0..ny {
                for kx in 0..nx {
                    // middle of the cube, relative to the anchor
                    let (cx, cy, cz) = (kx * XY - xd + XY / 2, ky * XY - yd + XY / 2, kz * Z + Z / 2);
                    let (sx, sy) = ((cx - cy).div_euclid(4), (cx + cy).div_euclid(8) - cz);
                    let near = [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2), (1, 2), (0, -1), (1, -1)];
                    for (col, row) in near.into_iter().filter_map(|(ddx, ddy)| frame_pixel(f, flipped, sx + ddx, sy + ddy)) {
                        covered[(row * f.width + col) as usize] = true;
                    }
                    let i = grid.index(kx, ky, kz);
                    grid.cells[i] = around.iter().find_map(|&(ddx, ddy)| {
                        let (col, row) = frame_pixel(f, flipped, sx + ddx, sy + ddy)?;
                        let c = f.pixels[(row * f.width + col) as usize];
                        (c != TRANSPARENT && !(no_black && c == BLACK)).then_some(c as u8)
                    });
                }
            }
        }
        (grid, covered)
    }

    fn index(&self, kx: i32, ky: i32, kz: i32) -> usize {
        ((kz * self.ny + ky) * self.nx + kx) as usize
    }

    fn filled(&self, kx: i32, ky: i32, kz: i32) -> bool {
        kx >= 0 && ky >= 0 && kz >= 0 && kx < self.nx && ky < self.ny && kz < self.nz && self.cells[self.index(kx, ky, kz)].is_some()
    }

    /// Was a cube itself to be seen in the original picture? Nothing of
    /// the item may lie before it, towards the viewer (one cube to +x and
    /// +y is half a cube higher on the same pixel).
    fn seen(&self, kx: i32, ky: i32, kz: i32) -> bool {
        (1..self.nx.max(self.ny) + 1).all(|t| !self.filled(kx + t, ky + t, kz + t / 2) && !self.filled(kx + t, ky + t, kz + (t + 1) / 2))
    }

    /// The colour for a cube on a back side, which was never drawn: its
    /// cubes would take the colour of the top, which lies in front of
    /// them (a counter would be black behind). It looks like the front
    /// instead, as seen in a mirror. (The cube on the front seen in the
    /// mirror is the outermost one of the same row that was drawn: the
    /// back layer of a wall has gaps where its picture ends, so a cube at
    /// a fixed depth may lie inside and take the wrong colour.)
    fn mirrored(&self, kx: i32, ky: i32, kz: i32) -> Option<u8> {
        // Open towards -x and -y (a corner, or a ragged back layer): the
        // side it lies nearer to, measured in the box's own size (a long
        // wall's back, not its end).
        let west = !self.filled(kx - 1, ky, kz);
        let north = !self.filled(kx, ky - 1, kz);
        let west = west && (!north || kx * self.ny <= ky * self.nx);
        let (mx, my) = if west {
            ((kx + 1..self.nx).rev().find(|&mx| self.filled(mx, ky, kz) && self.seen(mx, ky, kz))?, ky)
        } else if north {
            (kx, (ky + 1..self.ny).rev().find(|&my| self.filled(kx, my, kz) && self.seen(kx, my, kz))?)
        } else {
            return None;
        };
        self.cells[self.index(mx, my, kz)]
    }

    /// The highest cube of a column.
    fn top(&self, kx: i32, ky: i32) -> Option<i32> {
        (0..self.nz).rev().find(|&kz| self.filled(kx, ky, kz))
    }

    /// The model made of the cubes; only the cubes on the outside can
    /// ever be seen. `land`: a block one walks on.
    fn cubes(&self, xd: i32, yd: i32, land: bool) -> Model {
        let mut cubes = Vec::new();
        for kz in 0..self.nz {
            for ky in 0..self.ny {
                for kx in 0..self.nx {
                    let Some(colour) = self.cells[self.index(kx, ky, kz)] else { continue };
                    // (open only below: the view always looks down, the
                    // underside of a floor is never seen)
                    let outside = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1)]
                        .iter()
                        .any(|&(a, b, c)| !self.filled(kx + a, ky + b, kz + c));
                    if !outside {
                        continue;
                    }
                    let colour = if self.seen(kx, ky, kz) { colour } else { self.mirrored(kx, ky, kz).unwrap_or(colour) };
                    // the edges of a floor block's top: the pictures have a
                    // light border there, which the next block hid in the
                    // original (and the front edges' middles fall on the
                    // line where the top turns into the sides); turned, they
                    // made a grid of light lines: the top's colour from
                    // further inside instead (not on small things: a table
                    // keeps its rim)
                    let colour = match self.top(kx, ky) {
                        Some(t) if t == kz && land && kz > 0 && xd >= 64 && yd >= 64 && (kx <= 1 || ky <= 1 || kx >= self.nx - 2 || ky >= self.ny - 2) => {
                            let inward = |k: i32, n: i32| if k <= 1 { 2.min(n - 1) } else if k >= n - 2 { (n - 3).max(0) } else { k };
                            let (ix, iy) = (inward(kx, self.nx), inward(ky, self.ny));
                            self.top(ix, iy).filter(|&it| it == kz).and_then(|_| self.cells[self.index(ix, iy, kz)]).unwrap_or(colour)
                        }
                        _ => colour,
                    };
                    cubes.push(Cube { dx: (kx * XY - xd) as i16, dy: (ky * XY - yd) as i16, dz: (kz * Z) as i16, colour });
                }
            }
        }
        Model::Cubes(cubes)
    }
}

/// The pixel (column, row) of a frame at a position relative to its
/// anchor (the item's position), if it lies within the frame.
/// The picture to show turned for frame `frame` of a shape: itself, but
/// for one all of one colour (the black pieces of rock that cover what
/// lies beyond, meant to be seen only from the front: turned they stood
/// as a black wall) the rock of another frame about as large. Only for
/// tall things: black ground is the dark beyond the map, and stays.
fn stand_in(s: &Shape, frame: usize, info: &ShapeInfo) -> Option<usize> {
    let f = s.frames.get(frame)?;
    if info.z * 8 < 24 || !one_colour(f) {
        return Some(frame);
    }
    let off = |o: &Frame| (o.width - f.width).abs() + (o.height - f.height).abs();
    Some(s.frames.iter().enumerate().filter(|(_, o)| off(o) <= 8 && !one_colour(o)).min_by_key(|(_, o)| off(o)).map_or(frame, |(i, _)| i))
}

/// Is a picture all of one colour (but for a few pixels)?
fn one_colour(f: &Frame) -> bool {
    let mut seen = f.pixels.iter().filter(|&&c| c != TRANSPARENT);
    let Some(&first) = seen.next() else { return false };
    let (mut same, mut all) = (1usize, 1usize);
    for &c in seen {
        all += 1;
        same += (c == first) as usize;
    }
    all >= 64 && same * 100 >= all * 98
}

fn frame_pixel(f: &Frame, flipped: bool, sx: i32, sy: i32) -> Option<(i32, i32)> {
    let col = if flipped { f.xoff - 1 - sx } else { sx + f.xoff };
    let row = sy + f.yoff;
    (col >= 0 && row >= 0 && col < f.width && row < f.height).then_some((col, row))
}

/// Where a picture's anchor lies relative to the middle of the bottom of
/// a box of size `xd` x `yd`, on screen.
fn board_offset(xd: i32, yd: i32) -> (i32, i32) {
    let (fx, fy) = (-xd / 2, -yd / 2);
    (-(fx - fy).div_euclid(4), -(fx + fy).div_euclid(8))
}

/// The pictures of tree tops (found by looking at the maps). A tree is a
/// trunk (one or two pieces) with one or two tops laid beside it, where
/// their pictures fall onto the trunk in the original view; turned, each
/// top lay flat over its own place and the branches stuck out sideways.
/// (57: the dark tops in pieces, 199: the light one in one piece.)
const TREE_TOPS: [u32; 2] = [57, 199];
/// The pieces of tree trunks (see `TREE_TOPS`).
const TREE_TRUNKS: [u32; 1] = [56];

/// For each tree top among the things drawn: the trunk it hangs on (its
/// index, the trunk and its info). The trunk is the piece whose top
/// reaches up to the tree top and whose middle and top the top's picture
/// covers in the original view, the nearest to the picture's middle.
fn tree_tops(shapes: &mut Shapes, drawn: &[(usize, Item, ShapeInfo, Option<Rc<Model>>)]) -> HashMap<usize, (usize, Item, ShapeInfo)> {
    let mut out = HashMap::default();
    for (index, it, info, _) in drawn.iter().filter(|d| TREE_TOPS.contains(&d.1.shape)) {
        let Some(shape) = shapes.get(it.shape) else { continue };
        let Some(pic) = stand_in(&shape, it.frame as usize, info) else { continue };
        let f = &shape.frames[pic];
        // the picture's columns in the original view
        let ax = (it.x - it.y) / 4;
        let (left, right) = if it.flags & FLG_FLIPPED != 0 { (ax + f.xoff - f.width, ax + f.xoff) } else { (ax - f.xoff, ax - f.xoff + f.width) };
        let mid = (left + right) / 2;
        // and its rows
        let upper = (it.x + it.y) / 8 - it.z - f.yoff;
        let lower = upper + f.height;
        let trunk = drawn
            .iter()
            .filter(|(_, t, _, _)| TREE_TRUNKS.contains(&t.shape))
            .filter_map(|(i, t, ti, _)| {
                let (xd, yd, zd) = ti.footpad(t.flags & FLG_FLIPPED != 0);
                let (cx, cy) = (t.x - xd / 2, t.y - yd / 2);
                let tx = (cx - cy) / 4;
                let ty = (cx + cy) / 8 - t.z - zd;
                let fits = t.z < it.z && t.z + zd >= it.z - 32 && tx > left + 8 && tx < right - 8 && ty >= upper && ty <= lower + 16;
                fits.then(|| ((tx - mid).abs() + (t.z + zd - it.z).abs(), *i, *t, *ti))
            })
            .min_by_key(|c| c.0);
        if let Some((_, i, t, ti)) = trunk {
            out.insert(*index, (i, t, ti));
        }
    }
    // the side pieces of a top (beside the trunk) hang on the trunk of the
    // piece next to them at the same height
    let mut sides = Vec::new();
    for (index, it, ..) in drawn.iter().filter(|d| TREE_TOPS.contains(&d.1.shape) && !out.contains_key(&d.0)) {
        let next = drawn
            .iter()
            .filter(|(i, t, ..)| out.contains_key(i) && (t.z - it.z).abs() <= 16)
            .map(|(i, t, ..)| ((t.x - it.x).abs().max((t.y - it.y).abs()), *i))
            .filter(|&(far, _)| far <= 256)
            .min();
        if let Some((_, i)) = next {
            sides.push((*index, out[&i]));
        }
    }
    out.extend(sides);
    if crate::debug::env().trace {
        let tops = drawn.iter().filter(|d| TREE_TOPS.contains(&d.1.shape)).count();
        eprintln!("tree tops: {} of {tops} on their trunks", out.len());
    }
    out
}

/// A thing that is drawn as a flat picture standing upright.
fn upright_model(f: &Frame, flipped: bool, xd: i32, yd: i32) -> Model {
    let (mut sum, mut count) = (0i64, 0i64);
    for row in 0..f.height {
        for col in 0..f.width {
            if f.pixels[(row * f.width + col) as usize] != TRANSPARENT {
                sum += (if flipped { f.xoff - 1 - col } else { col - f.xoff }) as i64;
                count += 1;
            }
        }
    }
    let middle = if count > 0 { sum as f32 / count as f32 } else { 0.0 };
    Model::Upright { offset: board_offset(xd, yd), middle }
}

/// The turned projection of a view.
struct Projection<'a> {
    xf: &'a Xform,
    sin: f32,
    cos: f32,
    /// See `Xform::origin`.
    origin: (f64, f64),
}

impl<'a> Projection<'a> {
    fn new(xf: &'a Xform) -> Self {
        let (sin, cos) = xf.sin_cos();
        Projection { xf, sin, cos, origin: xf.origin() }
    }

    /// Where an offset in the world moves the picture, and by how much it
    /// comes nearer: the projection is linear, so that is the same wherever
    /// it is.
    fn offset(&self, x: f32, y: f32, z: f32) -> (f32, f32, f32) {
        let (rx, ry) = (self.cos * x - self.sin * y, self.sin * x + self.cos * y);
        ((rx - ry) / 4.0, (rx + ry) / 8.0 - z, rx + ry + 8.0 * z)
    }

    /// How near a spot on the ground is to the viewer (the depth without
    /// its height).
    fn ground(&self, x: i32, y: i32) -> f32 {
        let (cx, cy, _) = self.xf.cam;
        self.offset((x - cx) as f32, (y - cy) as f32, 0.0).2
    }

    /// A world position in the view (in the world's pixel grid, moved by
    /// whole pixels) and its depth.
    fn point(&self, x: i32, y: i32, z: i32) -> (f32, f32, f32) {
        let (cx, cy, cz) = self.xf.cam;
        let (sx, sy) = self.xf.projected(x as f64, y as f64, z as f64);
        let d = self.offset((x - cx) as f32, (y - cy) as f32, (z - cz) as f32).2;
        ((sx - self.origin.0) as f32, (sy - self.origin.1) as f32, d)
    }
}

/// One thing to draw.
enum Job {
    /// The cubes of a model (`slot` in `DrawList::cubes`) at a position
    /// in the view and its depth.
    Cubes { slot: usize, ax: f32, ay: f32, ad: f32, id: u32, trans: bool, cut: bool },
    /// An upright picture (`pic` in `DrawList::boards`).
    Board { pic: usize, ox: i32, oy: i32, mirror: bool, base: f32, foot: i32, top: i32, bias: f32, id: u32, trans: bool, cut: bool },
}

impl Job {
    fn translucent(&self) -> bool {
        match *self {
            Job::Cubes { trans, .. } | Job::Board { trans, .. } => trans,
        }
    }
}

/// What a turned picture is made of.
#[derive(Default)]
struct DrawList {
    jobs: Vec<Job>,
    /// Per model drawn as cubes: its cubes on screen (see `Placed`) ...
    cubes: Vec<PlacedCubes>,
    /// ... and which model is where in these lists.
    slots: HashMap<*const Model, usize>,
    /// The pictures of the upright things: shape and frame.
    boards: Vec<(Rc<Shape>, usize)>,
    painted: Vec<Painted>,
    /// Seeing through: the middle of the Avatar's body on screen, and
    /// how near (depth on the ground) a thing must be to be cut away.
    hole: Option<(f32, f32)>,
    near: f32,
    /// Where the Avatar's picture lies on screen (x0, y0, x1, y1).
    av_rect: Option<(i32, i32, i32, i32)>,
    /// The Avatar's height.
    floor: i32,
    /// Seeing through: flat ground with no room below it (the top of a
    /// cliff, a hill): not cut away while his outline is shown - a round
    /// hole in the landscape wandering with him looked odd.
    ground: crate::hash::HashSet<usize>,
}

impl DrawList {
    /// Seeing through: is this thing cut away round the Avatar? Reaching
    /// up to his chest or higher (a railing or a low wall in front of
    /// him hides little and stays), and all of its box nearer than he
    /// stands (not the wall behind him, nor the floor; not he himself or
    /// other people).
    fn cut_away(&self, index: usize, it: &Item, info: &ShapeInfo, proj: &Projection) -> bool {
        let (xd, yd, zd) = info.footpad(it.flags & FLG_FLIPPED != 0);
        self.hole.is_some()
            && !self.ground.contains(&index)
            && !info.translucent
            && !it.is_actor()
            && it.z + zd > self.floor + 32
            && [(0, 0), (xd, 0), (0, yd), (xd, yd)].iter().all(|&(a, b)| proj.ground(it.x - a, it.y - b) > self.near)
    }

    /// Adds an item drawn as cubes; the cubes of a model are put on
    /// screen once for all items using it.
    fn add_cubes(&mut self, model: &Rc<Model>, index: usize, it: &Item, info: &ShapeInfo, pal: &Palette, proj: &Projection, kept: &mut Placed) {
        let Model::Cubes(cubes) = &**model else { return };
        let key = Rc::as_ptr(model);
        let slot = match self.slots.get(&key) {
            Some(&slot) => slot,
            None => {
                let placed = match kept.models.get(&(key, info.translucent)) {
                    Some((_, p)) => p.clone(),
                    None => {
                        let mut placed: Vec<_> = cubes
                            .iter()
                            .map(|q| {
                                let (sx, sy, d) = proj.offset(q.dx as f32 + XY as f32 / 2.0, q.dy as f32 + XY as f32 / 2.0, q.dz as f32 + Z as f32 / 2.0);
                                let colour = if info.translucent { q.colour as u32 } else { pal.colors[q.colour as usize] };
                                (sx, sy, d, colour)
                            })
                            .collect();
                        // by rows: each band of the picture finds its own at
                        // once (not while the view turns: kept only for
                        // one picture then)
                        let sorted = (proj.xf.angle / 90.0).fract().abs() <= 0.01;
                        if sorted {
                            placed.sort_by(|a, b| a.1.total_cmp(&b.1));
                        }
                        let lo = placed.iter().map(|p| p.1).fold(f32::MAX, f32::min);
                        let hi = placed.iter().map(|p| p.1).fold(f32::MIN, f32::max);
                        // (also the columns they reach, and the nearest)
                        let left = placed.iter().map(|p| p.0).fold(f32::MAX, f32::min);
                        let right = placed.iter().map(|p| p.0).fold(f32::MIN, f32::max);
                        let nearest = placed.iter().map(|p| p.2).fold(f32::MIN, f32::max);
                        let p: PlacedCubes = std::sync::Arc::new((placed, (lo - 2.0, hi + 4.0), (left - 2.0, right + 4.0, nearest), sorted));
                        kept.models.insert((key, info.translucent), (model.clone(), p.clone()));
                        p
                    }
                };
                self.cubes.push(placed);
                self.slots.insert(key, self.cubes.len() - 1);
                self.cubes.len() - 1
            }
        };
        let (ax, ay, ad) = proj.point(it.x, it.y, it.z);
        let flipped = it.flags & FLG_FLIPPED != 0;
        let cut = self.cut_away(index, it, info, proj);
        self.jobs.push(Job::Cubes { slot, ax, ay, ad, id: index as u32 + 1, trans: info.translucent, cut });
        self.painted.push(Painted { index, sx: ax as i32, sy: ay as i32, shape: it.shape, frame: it.frame, flipped });
    }
}

/// A band of rows of the picture (rows `y0..y1`), drawn by one thread.
struct Band<'a> {
    y0: i32,
    y1: i32,
    w: i32,
    pixels: &'a mut [u32],
    depth: &'a mut [f32],
    ids: &'a mut [u32],
    behind: &'a mut [u32],
    /// Per pixel: the translucent thing last mixed into it.
    mixed: Vec<u32>,
    /// Seeing through, per pixel: the nearest of what may be cut away, and
    /// of the Avatar's figure (`av_id`), drawn or not.
    /// (in the rectangle `rect` round his picture: x0, y0, x1, y1)
    rect: (i32, i32, i32, i32),
    cut_depth: Vec<f32>,
    av_depth: Vec<f32>,
    /// ... and of everything else solid (what stays when the hole opens);
    /// whether the thing being drawn may be cut away.
    kept_depth: Vec<f32>,
    cutting: bool,
    av_id: u32,
    colours: &'a [u32; 256],
    xform: &'a [(u32, u32, u32, u32); 256],
}

impl Band<'_> {
    /// The index of a pixel of the band.
    #[inline(always)]
    fn at(&self, px: i32, py: i32) -> Option<usize> {
        (px >= 0 && py >= self.y0 && px < self.w && py < self.y1).then(|| ((py - self.y0) * self.w + px) as usize)
    }

    /// Does the rectangle (x0, y0, x1, y1) reach into the Avatar's?
    fn near_avatar(&self, (x0, y0, x1, y1): (f32, f32, f32, f32)) -> bool {
        let (rx0, ry0, rx1, ry1) = self.rect;
        rx0 < rx1 && x0 < rx1 as f32 && x1 >= rx0 as f32 && y0 < ry1 as f32 && y1 >= ry0 as f32
    }

    /// Is everything in the rectangle (x0, y0, x1, y1) of the picture
    /// already nearer than `d` (and drawn)?
    fn hidden(&self, (x0, y0, x1, y1): (f32, f32, f32, f32), d: f32) -> bool {
        let (xa, xb) = ((x0.floor() as i32).max(0), (x1.ceil() as i32).min(self.w));
        let (ya, yb) = ((y0.floor() as i32).max(self.y0), (y1.ceil() as i32).min(self.y1));
        if xa >= xb || ya >= yb {
            return true;
        }
        for yy in ya..yb {
            let row = ((yy - self.y0) * self.w) as usize;
            if self.depth[row + xa as usize..row + xb as usize].iter().any(|&p| p <= d) {
                return false;
            }
        }
        true
    }

    /// Seeing through: the place of a pixel in the rectangle round the
    /// Avatar's picture.
    #[inline(always)]
    fn in_rect(&self, px: i32, py: i32) -> Option<usize> {
        let (x0, y0, x1, y1) = self.rect;
        (px >= x0 && px < x1 && py >= y0 && py < y1).then(|| ((py - y0) * (x1 - x0) + px - x0) as usize)
    }

    /// Seeing through: something that may be cut away is at this pixel.
    fn note_cut(&mut self, px: i32, py: i32, d: f32) {
        if let Some(p) = self.in_rect(px, py) {
            self.cut_depth[p] = self.cut_depth[p].max(d);
        }
    }

    /// A solid pixel, if nothing nearer is there.
    #[inline(always)]
    fn plot(&mut self, px: i32, py: i32, d: f32, colour: u32, id: u32) {
        let Some(p) = self.at(px, py) else { return };
        if !self.cutting && id != self.av_id {
            if let Some(q) = self.in_rect(px, py) {
                self.kept_depth[q] = self.kept_depth[q].max(d);
            }
        }
        if d > self.depth[p] {
            if self.ids[p] != id {
                self.behind[p] = self.ids[p];
            }
            self.depth[p] = d;
            self.ids[p] = id;
            self.pixels[p] = colour;
        } else if self.ids[p] != id && self.behind[p] == 0 {
            self.behind[p] = id;
        }
    }

    /// A translucent pixel mixed over what is drawn, as in the original.
    /// Translucent things lie on the ground they light, so they count as
    /// seen even a little behind it; every pixel is mixed only once per
    /// thing.
    fn mix(&mut self, px: i32, py: i32, d: f32, c: u32, id: u32) {
        let Some(p) = self.at(px, py) else { return };
        if self.mixed[p] == id || d + 48.0 < self.depth[p] {
            return;
        }
        self.mixed[p] = id;
        let (r, g, b, a) = self.xform[c as usize];
        self.pixels[p] = if a == 0 {
            self.colours[c as usize]
        } else {
            let dst = self.pixels[p];
            let ia = 256 - a;
            let ch = |dv: u32, sv: u32| ((dv * ia + 256 * sv) >> 8).min(255);
            (ch((dst >> 16) & 0xFF, r) << 16) | (ch((dst >> 8) & 0xFF, g) << 8) | ch(dst & 0xFF, b)
        };
    }

    /// The cubes of a model placed at `(ax, ay)` with depth `ad`; `span`:
    /// the rows they reach relative to it.
    fn cubes(&mut self, cubes: &[(f32, f32, f32, u32)], sorted: bool, (lo, hi): (f32, f32), (ax, ay, ad): (f32, f32, f32), id: u32, trans: bool, slant: bool, cut: bool, hole: Option<(f32, f32, f32)>) {
        // nothing of it in this band?
        if ay + hi < self.y0 as f32 || ay + lo >= self.y1 as f32 {
            return;
        }
        let (cw, ch) = if slant { (3, 3) } else { (2, 3) };
        self.cutting = cut;
        // (the cubes are sorted by rows: only those reaching this band)
        let (first, last) = if sorted {
            (cubes.partition_point(|c| c.1 < self.y0 as f32 - ay - ch as f32 - 1.0), cubes.partition_point(|c| c.1 < self.y1 as f32 - ay + 2.0))
        } else {
            (0, cubes.len())
        };
        for &(ox, oy, od, colour) in &cubes[first..last.max(first)] {
            let py = (ay + oy).floor() as i32 - 1;
            if py + ch <= self.y0 || py >= self.y1 {
                continue;
            }
            let px = (ax + ox).floor() as i32 - 1;
            let d = ad + od;
            // the common case (solid, not cut away, away from the Avatar's
            // rectangle): straight into the band
            let (rx0, ry0, rx1, ry1) = self.rect;
            if !cut && !trans && (px >= rx1 || px + cw <= rx0 || py >= ry1 || py + ch <= ry0) {
                let (xa, xb) = (px.max(0), (px + cw).min(self.w));
                for yy in py.max(self.y0)..(py + ch).min(self.y1) {
                    let row = ((yy - self.y0) * self.w) as usize;
                    for xx in xa..xb {
                        let p = row + xx as usize;
                        if d > self.depth[p] {
                            if self.ids[p] != id {
                                self.behind[p] = self.ids[p];
                            }
                            self.depth[p] = d;
                            self.ids[p] = id;
                            self.pixels[p] = colour;
                        } else if self.ids[p] != id && self.behind[p] == 0 {
                            self.behind[p] = id;
                        }
                    }
                }
                continue;
            }
            for yy in py..py + ch {
                for xx in px..px + cw {
                    if cut {
                        self.note_cut(xx, yy, d);
                        if hole.is_some_and(|h| in_hole(h, xx, yy)) {
                            continue;
                        }
                    }
                    if !trans {
                        self.plot(xx, yy, d, colour, id);
                    } else if self.xform[colour as usize].3 == 0 {
                        // a colour of a translucent thing that is not mixed
                        // (the wooden screens in the mausoleum): solid, as
                        // in the original
                        self.plot(xx, yy, d, self.colours[colour as usize], id);
                    } else if (xx + yy) & 1 == 0 {
                        // the original's glow is dithered: every other pixel
                        self.mix(xx, yy, d, colour, id);
                    }
                }
            }
        }
    }

    /// An upright picture with its anchor at `(ox, oy)`.
    fn board(&mut self, f: &Frame, (ox, oy): (i32, i32), mirror: bool, base: f32, foot: i32, top: i32, bias: f32, id: u32, trans: bool, cut: bool, hole: Option<(f32, f32, f32)>) {
        let top_row = oy - f.yoff;
        if top_row + f.height <= self.y0 || top_row >= self.y1 {
            return;
        }
        self.cutting = cut;
        // nothing above the ceiling (`top` over the foot)
        let first = foot.saturating_sub(top).saturating_sub(top_row).max(0);
        for row in (self.y0 - top_row).max(first)..(self.y1 - top_row).min(f.height) {
            let py = top_row + row;
            // higher up on the board is higher up in the world; what
            // reaches below the box (a lantern's post) stands in front
            let d = base + 8.0 * (foot - py).abs() as f32 + bias;
            for col in 0..f.width {
                let c = f.pixels[(row * f.width + col) as usize];
                if c == TRANSPARENT {
                    continue;
                }
                let px = if mirror { ox + f.xoff - 1 - col } else { ox - f.xoff + col };
                if cut {
                    self.note_cut(px, py, d);
                    if hole.is_some_and(|h| in_hole(h, px, py)) {
                        continue;
                    }
                }
                if id == self.av_id {
                    if let Some(p) = self.in_rect(px, py) {
                        self.av_depth[p] = self.av_depth[p].max(d);
                    }
                }
                if trans {
                    self.mix(px, py, d, c as u32, id);
                } else {
                    self.plot(px, py, d, self.colours[c as usize], id);
                }
            }
        }
    }
}

impl TurnView {
    /// Is a shape and frame a piece of a sloped roof: marked as roof, flat
    /// (no height in the game's data, a flat picture): the slope is only
    /// painted on it, with the ridges from the corners to the middle.
    fn is_roof_piece(&mut self, shapes: &mut Shapes, it: &Item, info: &ShapeInfo) -> bool {
        if !info.roof {
            return false;
        }
        let (xd, yd, zd) = info.footpad(it.flags & FLG_FLIPPED != 0);
        if zd != 0 || xd < 32 || yd < 32 {
            return false;
        }
        let key = (it.shape, it.frame);
        if let Some(&known) = self.roof_piece.get(&key) {
            return known;
        }
        // (flat on screen too: a roof drawn with height is left as it is)
        let flat = shapes.get(it.shape).and_then(|s| s.frames.get(it.frame as usize).map(|f| f.height)).is_some_and(|fh| fh <= (xd + yd) / 8 + 2);
        let piece = flat && !info.translucent && xd >= 64 && yd >= 64;
        if crate::debug::env().models {
            eprintln!("roof piece? shape {} frame {} box {xd}x{yd}: {piece}", it.shape, it.frame);
        }
        self.roof_piece.insert(key, piece);
        piece
    }

    /// Does a room lie under a flat piece: the floor under its middle a
    /// storey lower (not a carpet on the floor, not the ground itself).
    fn over_room(&mut self, scene: &Scene, it: &Item, info: &ShapeInfo) -> bool {
        let key = (it.id, it.x, it.y, it.z);
        if let Some(&known) = self.roof_hollow.get(&key) {
            return known;
        }
        let (xd, yd, _) = info.footpad(it.flags & FLG_FLIPPED != 0);
        let (mx, my) = (it.x - xd / 2, it.y - yd / 2);
        let floor = scene.items.iter().filter(|o| o.in_world() && o.z < it.z && o.id != it.id).filter_map(|o| {
            let oi = scene.infos.get(o.shape as usize)?;
            let (oxd, oyd, ozd) = oi.footpad(o.flags & FLG_FLIPPED != 0);
            (oi.land && mx < o.x && mx >= o.x - oxd && my < o.y && my >= o.y - oyd).then_some(o.z + ozd)
        }).max();
        let hollow = floor.is_some_and(|top| top <= it.z - ROOM_MIN);
        if self.roof_hollow.len() > 20_000 {
            self.roof_hollow.clear();
        }
        self.roof_hollow.insert(key, hollow);
        hollow
    }

    /// Sloped roofs: their pieces lie flat at the height of the eaves and
    /// the slope is only painted on them; turned, the painting looked
    /// wrong. The pieces lying side by side at one height are made one
    /// roof: each spot rises with its distance from the nearest edge (the
    /// ridge in the middle, hips at the corners, where the paintings have
    /// them), coloured from the pictures put together as in the original. Returns per item index: the whole
    /// roof (for its frontmost piece) or None (the other pieces).
    fn roofs(&mut self, scene: &Scene, drawn: &[(usize, Item, ShapeInfo, Option<Rc<Model>>)], shapes: &mut Shapes, (w, h): (i32, i32)) -> HashMap<usize, Option<Rc<Model>>> {
        let mut out = HashMap::default();
        // every piece near the view (also those just outside it: the roof
        // must not change shape while the view moves)
        let on_screen: Vec<usize> = drawn.iter().map(|d| d.0).collect();
        let mut seeds = Vec::new();
        for (index, it, info, _) in drawn {
            if self.is_roof_piece(shapes, it, info) && self.over_room(scene, it, info) {
                seeds.push((*index, *it, *info));
            }
        }
        if seeds.is_empty() {
            return out;
        }
        let reach = 2 * w + 4 * h + 2048;
        let (mx, my) = (seeds[0].1.x, seeds[0].1.y);
        let mut pieces: Vec<(usize, Item, ShapeInfo)> = Vec::new();
        for (index, it) in scene.items.iter().enumerate() {
            if !it.in_world() || (it.x - mx).abs() > reach || (it.y - my).abs() > reach || it.flags & FLG_INVISIBLE != 0 {
                continue;
            }
            if scene.z_limit.is_some_and(|limit| it.z >= limit) {
                continue;
            }
            let Some(info) = scene.infos.get(it.shape as usize).copied() else { continue };
            if self.is_roof_piece(shapes, it, &info) && self.over_room(scene, it, &info) {
                pieces.push((index, *it, info));
            }
        }
        // pieces touching at the same height belong together
        let n = pieces.len();
        let mut group: Vec<usize> = (0..n).collect();
        fn root(g: &mut [usize], mut i: usize) -> usize {
            while g[i] != i {
                g[i] = g[g[i]];
                i = g[i];
            }
            i
        }
        let bounds = |p: &(usize, Item, ShapeInfo)| {
            let (xd, yd, _) = p.2.footpad(p.1.flags & FLG_FLIPPED != 0);
            (p.1.x - xd, p.1.y - yd, p.1.x, p.1.y)
        };
        for a in 0..n {
            for b in a + 1..n {
                let (pa, pb) = (&pieces[a], &pieces[b]);
                if pa.1.z != pb.1.z {
                    continue;
                }
                let (ax0, ay0, ax1, ay1) = bounds(pa);
                let (bx0, by0, bx1, by1) = bounds(pb);
                if ax0 <= bx1 && bx0 <= ax1 && ay0 <= by1 && by0 <= ay1 {
                    let (ra, rb) = (root(&mut group, a), root(&mut group, b));
                    group[ra] = rb;
                }
            }
        }
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::default();
        for i in 0..n {
            let g = root(&mut group, i);
            groups.entry(g).or_default().push(i);
        }
        for members in groups.values() {
            let members: Vec<(usize, Item, ShapeInfo)> = members.iter().map(|&i| pieces[i]).collect();
            if !members.iter().any(|m| on_screen.contains(&m.0)) {
                continue;
            }
            // the frontmost piece carries the roof
            let Some(anchor) = members.iter().max_by_key(|m| (m.1.x + m.1.y, m.0)).copied() else { continue };
            let key = {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                for m in &members {
                    (m.1.id, m.1.x, m.1.y, m.1.z, m.1.shape, m.1.frame, m.1.flags & FLG_FLIPPED).hash(&mut hasher);
                }
                hasher.finish()
            };
            let model = match self.roof_models.get(&key) {
                Some(m) => m.clone(),
                None => {
                    let Some(m) = roof_model(&members, &anchor.1, shapes) else { continue };
                    if self.roof_models.len() > 400 {
                        self.roof_models.clear();
                        self.placed.models.clear();
                    }
                    let m = Rc::new(m);
                    self.roof_models.insert(key, m.clone());
                    m
                }
            };
            for m in &members {
                out.insert(m.0, if m.0 == anchor.0 { Some(model.clone()) } else { None });
            }
        }
        out
    }
}

/// How far a floor must lie under a roof piece for a room under it.
const ROOM_MIN: i32 = 32;

/// How steep the roofs are made (height per distance from the eaves).
const ROOF_SLOPE: f32 = 0.25;

/// A sloped roof as cubes (see `TurnView::roofs`), relative to `anchor`.
fn roof_model(members: &[(usize, Item, ShapeInfo)], anchor: &Item, shapes: &mut Shapes) -> Option<Model> {
    let fl = |it: &Item| it.flags & FLG_FLIPPED != 0;
    let mut pics = Vec::new();
    for m in members {
        let s = shapes.get(m.1.shape)?;
        pics.push((m.1, m.2, s));
    }
    let x0 = pics.iter().map(|p| p.0.x - p.1.footpad(fl(&p.0)).0).min()?;
    let y0 = pics.iter().map(|p| p.0.y - p.1.footpad(fl(&p.0)).1).min()?;
    let x1 = pics.iter().map(|p| p.0.x).max()?;
    let y1 = pics.iter().map(|p| p.0.y).max()?;
    let z = anchor.z;
    let (nx, ny) = ((x1 - x0) / XY, (y1 - y0) / XY);
    if nx <= 0 || ny <= 0 || nx * ny > 200_000 {
        return None;
    }
    let mut inside = vec![false; (nx * ny) as usize];
    for p in &pics {
        let (xd, yd, _) = p.1.footpad(fl(&p.0));
        for ky in ((p.0.y - yd - y0) / XY).max(0)..((p.0.y - y0) / XY).min(ny) {
            for kx in ((p.0.x - xd - x0) / XY).max(0)..((p.0.x - x0) / XY).min(nx) {
                inside[(ky * nx + kx) as usize] = true;
            }
        }
    }
    let is_in = |kx: i32, ky: i32| kx >= 0 && ky >= 0 && kx < nx && ky < ny && inside[(ky * nx + kx) as usize];
    // how far (cells) to the nearest edge, straight across
    let mut dist = vec![0i32; (nx * ny) as usize];
    for ky in 0..ny {
        for kx in 0..nx {
            if !is_in(kx, ky) {
                continue;
            }
            let steps = |dx: i32, dy: i32| (1..).find(|&t| !is_in(kx + dx * t, ky + dy * t)).unwrap_or(1);
            dist[(ky * nx + kx) as usize] = steps(1, 0).min(steps(-1, 0)).min(steps(0, 1)).min(steps(0, -1));
        }
    }
    // the pictures put together: the colour at a point of the world as
    // the original shows it (the piece drawn last in front)
    let mut order: Vec<usize> = (0..pics.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(pics[i].0.x + pics[i].0.y));
    let colour_at = |px: i32, py: i32, pz: i32| -> Option<u8> {
        for &i in &order {
            let (it, _, s) = &pics[i];
            let f = s.frames.get(it.frame as usize)?;
            let (rx, ry, rz) = (px - it.x, py - it.y, pz - it.z);
            let (sx, sy) = ((rx - ry).div_euclid(4), (rx + ry).div_euclid(8) - rz);
            if let Some((col, row)) = frame_pixel(f, fl(it), sx, sy) {
                let c = f.pixels[(row * f.width + col) as usize];
                if c != TRANSPARENT {
                    return Some(c as u8);
                }
            }
        }
        None
    };
    let middle = |kx: i32, ky: i32| (x0 + kx * XY + XY / 2, y0 + ky * XY + XY / 2);
    let height = |d: i32| ((d as f32 - 0.5) * XY as f32 * ROOF_SLOPE).round() as i32;
    let around: Vec<(i32, i32)> = (0..=3).flat_map(ring).collect();
    let hgt = |kx: i32, ky: i32| if is_in(kx, ky) { height(dist[(ky * nx + kx) as usize]) } else { 0 };
    let mut cubes = Vec::new();
    for ky in 0..ny {
        for kx in 0..nx {
            if !is_in(kx, ky) {
                continue;
            }
            let hh = hgt(kx, ky).max(0);
            let (cx, cy) = middle(kx, ky);
            // (the painting seen from above: where the spot lies on the flat piece)
            let Some(colour) = around.iter().find_map(|&(dx, dy)| colour_at(cx + dx * 4, cy + dy * 4, z)) else { continue };
            // down to the lowest neighbour (no gaps where it is steep; the
            // eaves at the edges)
            let low = [(1, 0), (-1, 0), (0, 1), (0, -1)].iter().map(|&(a, b)| hgt(kx + a, ky + b)).min().unwrap_or(0).min(hh);
            for dz in low.max(0)..=hh {
                cubes.push(Cube { dx: (x0 + kx * XY - anchor.x) as i16, dy: (y0 + ky * XY - anchor.y) as i16, dz: dz as i16, colour });
            }
        }
    }
    Some(Model::Cubes(cubes))
}

impl TurnView {
    /// A tree top (see `tree_tops`): its picture standing upright over the
    /// middle of its trunk, where it is beside it in the original view
    /// (mirrored with it every other quarter turn), as near as the trunk.
    #[allow(clippy::too_many_arguments)]
    fn add_crown(&mut self, list: &mut DrawList, shapes: &mut Shapes, proj: &Projection, quarter: i32, index: usize, it: &Item, info: &ShapeInfo, trunk: &Item, tinfo: &ShapeInfo) {
        let Some(shape) = shapes.get(it.shape) else { return };
        let Some(pic) = stand_in(&shape, it.frame as usize, info) else { return };
        let flipped = it.flags & FLG_FLIPPED != 0;
        let odd = quarter % 2 == 1;
        let (xd, yd, _) = tinfo.footpad(trunk.flags & FLG_FLIPPED != 0);
        let (cx, cy) = (trunk.x - xd / 2, trunk.y - yd / 2);
        // where the top's picture is beside the trunk's middle on the
        // original screen
        let dx = ((it.x - it.y) - (cx - cy)) as f32 / 4.0;
        let dy = ((it.x + it.y) - (cx + cy)) as f32 / 8.0 - (it.z - trunk.z) as f32;
        let (fx, fy, _) = proj.point(cx, cy, trunk.z);
        let ox = if odd { (fx - dx).round() as i32 + 1 } else { (fx + dx).round() as i32 };
        let oy = (fy + dy).round() as i32;
        let base = [(0, 0), (xd, 0), (0, yd), (xd, yd)]
            .iter()
            .map(|&(a, b)| proj.point(trunk.x - a, trunk.y - b, trunk.z).2)
            .fold(f32::MIN, f32::max);
        let foot = fy.round() as i32;
        let mirror = flipped ^ odd;
        let id = index as u32 + 1;
        list.boards.push((shape, pic));
        let cut = list.cut_away(index, it, info, proj);
        list.jobs.push(Job::Board { pic: list.boards.len() - 1, ox, oy, mirror, base, foot, top: i32::MAX, bias: 0.0, id, trans: info.translucent, cut });
        list.painted.push(Painted { index, sx: ox, sy: oy, shape: it.shape, frame: it.frame, flipped: mirror });
    }

    /// A floor block's model without the sides `sides` (see `inner`):
    /// what is left of them is the top layer.
    fn inner_model(&mut self, m: &Rc<Model>, sides: u8, xd: i32, yd: i32) -> Rc<Model> {
        let key = (Rc::as_ptr(m), sides);
        if let Some((_, inner)) = self.inner.get(&key) {
            return inner.clone();
        }
        let Model::Cubes(cubes) = &**m else { return m.clone() };
        let (nx, ny) = (xd / XY, yd / XY);
        // the top of each column (the ground is not always even)
        let mut tops: HashMap<(i16, i16), i16> = HashMap::default();
        for q in cubes {
            let t = tops.entry((q.dx, q.dy)).or_insert(q.dz);
            *t = (*t).max(q.dz);
        }
        let kept = cubes
            .iter()
            .filter(|q| {
                let (kx, ky) = ((q.dx as i32 + xd) / XY, (q.dy as i32 + yd) / XY);
                // what lies against another block: only its top stays
                let covered = (kx == nx - 1 && sides & 1 != 0) || (kx == 0 && sides & 2 != 0) || (ky == ny - 1 && sides & 4 != 0) || (ky == 0 && sides & 8 != 0);
                let open = (kx == nx - 1 && sides & 1 == 0) || (kx == 0 && sides & 2 == 0) || (ky == ny - 1 && sides & 4 == 0) || (ky == 0 && sides & 8 == 0);
                !covered || open || tops.get(&(q.dx, q.dy)) == Some(&q.dz)
            })
            .map(|q| Cube { dx: q.dx, dy: q.dy, dz: q.dz, colour: q.colour })
            .collect();
        let inner = Rc::new(Model::Cubes(kept));
        if self.inner.len() > 4000 {
            self.inner.clear();
        }
        self.inner.insert(key, (m.clone(), inner.clone()));
        inner
    }
}

/// People under a floor or roof (a soldier in the hall below the palace
/// roof): the lowest one above each, by index. Their pictures reach
/// higher than their box (a halberd); in the original the roof is drawn
/// over them, turned that part would stick out through it.
fn ceilings(drawn: &[(usize, Item, ShapeInfo, Option<Rc<Model>>)]) -> HashMap<usize, i32> {
    let mut found = HashMap::default();
    for (index, it, info, _) in drawn.iter().filter(|d| d.1.is_actor()) {
        let (xd, yd, zd) = info.footpad(it.flags & FLG_FLIPPED != 0);
        let (mx, my) = (it.x - xd / 2, it.y - yd / 2);
        let above = drawn.iter().filter(|(_, o, oi, m)| {
            let (oxd, oyd, _) = oi.footpad(o.flags & FLG_FLIPPED != 0);
            matches!(m.as_deref(), Some(Model::Cubes(..)))
                && !oi.translucent
                && o.z >= it.z + zd
                && (o.x - oxd..o.x).contains(&mx)
                && (o.y - oyd..o.y).contains(&my)
        });
        if let Some(z) = above.map(|d| d.1.z).min() {
            found.insert(*index, z);
        }
    }
    found
}

/// Is a pixel cut away by the hole round the Avatar at `(hx, hy)`? In
/// its outer part every other one.
fn in_hole((hx, hy, open): (f32, f32, f32), x: i32, y: i32) -> bool {
    let r = ((x as f32 - hx).powi(2) + (y as f32 - hy).powi(2)).sqrt() / open;
    r < HOLE_SOFT || (r < HOLE && (x + y) & 1 == 0)
}

/// Palette index of black (the gaps painted between bones, see `model`).
const BLACK: u16 = 0;

/// Is a picture of something lying on the floor painted with black
/// between its pieces (bones, rubble): a fifth or more of it black, and
/// a tenth of that black inside the picture, not at its edge (twigs
/// along the eaves and plates have a black edge: that stays) - or half
/// of it black (a heap of skulls in its own shadow).
fn black_between(f: &Frame) -> bool {
    let at = |c: i32, r: i32| (c >= 0 && r >= 0 && c < f.width && r < f.height).then(|| f.pixels[(r * f.width + c) as usize]);
    let (mut drawn, mut black, mut inner) = (0, 0, 0);
    for r in 0..f.height {
        for c in 0..f.width {
            match at(c, r) {
                Some(TRANSPARENT) | None => continue,
                Some(BLACK) => {
                    black += 1;
                    inner += [(-1, 0), (1, 0), (0, -1), (0, 1)].iter().all(|&(dx, dy)| at(c + dx, r + dy).is_some_and(|p| p != TRANSPARENT)) as i32;
                }
                Some(_) => {}
            }
            drawn += 1;
        }
    }
    drawn > 0 && black * 5 >= drawn && (inner * 10 >= black || black * 2 >= drawn)
}

/// Where the original never drew anything (under a walkway, behind a
/// gate, the side of a raised piece of ground the original showed only
/// from the other side) the turned view has holes. A hole with something
/// drawn above and below it is filled in shadow, with the grain of what
/// lies below mirrored up into it (a bank of earth under a lawn, not
/// streaks of the lawn's edge running down); open spaces (beyond the edge
/// of the map) stay.
/// The colour the sides never drawn get (per 100 of the brightness).
const EARTH: (u32, u32, u32) = (118, 98, 72);

/// The colour (per 100 of the brightness, as `EARTH`) of the side never
/// drawn below row `start` of column `x`: that of the few pixels above
/// it, or earth where they are green (grass on a bank).
fn side_tint(surf: &Surface, ids: &[u32], x: i32, start: i32) -> (u32, u32, u32) {
    let w = surf.width;
    let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
    for yy in (start - 4).max(0)..start {
        let i = (yy * w + x) as usize;
        if ids[i] != 0 {
            let c = surf.pixels[i];
            r += c >> 16 & 0xFF;
            g += c >> 8 & 0xFF;
            b += c & 0xFF;
        }
    }
    let luma = (30 * r + 59 * g + 11 * b) / 100;
    if luma == 0 || (g * 10 > r * 11 && g * 10 > b * 11) {
        return EARTH;
    }
    let t = |c: u32| (c * 100 / luma).min(160);
    (t(r), t(g), t(b))
}

fn fill_gaps(surf: &mut Surface, ids: &[u32], person: &dyn Fn(u32) -> bool) {
    const MOST: i32 = 64;
    let (w, h) = (surf.width, surf.height);
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if ids[(y * w + x) as usize] != 0 {
                y += 1;
                continue;
            }
            let start = y;
            while y < h && ids[(y * w + x) as usize] == 0 {
                y += 1;
            }
            // rows start..y are empty
            if start == 0 || y >= h || y - start > MOST {
                continue;
            }
            let above = surf.pixels[((start - 1) * w + x) as usize];
            // the colour of the side: that of the thing above it (the top
            // of a wall in a dungeon is stone, its side too) - under grass
            // earth (a river bank)
            let tint = side_tint(surf, ids, x, start);
            // darker towards the top (under the overhang); only the
            // brightness of what is mirrored, in that colour (the water
            // and reeds below a river bank mirrored blue into it)
            let shade = |c: u32, k: u32| {
                let luma = (30 * (c >> 16 & 0xFF) + 59 * (c >> 8 & 0xFF) + 11 * (c & 0xFF)) / 100;
                let ch = |t: u32| (luma * t / 100 * k / 100).min(255);
                ch(tint.0) << 16 | ch(tint.1) << 8 | ch(tint.2)
            };
            let len = y - start;
            // (where a person stands below, the ground beside him is
            // mirrored: the Avatar looked out of the wall as from a mirror)
            let beside = |pixels: &[u32], row: i32| -> Option<u32> {
                (1..48).flat_map(|d| [x - d, x + d]).filter(|&xx| xx >= 0 && xx < w).find_map(|xx| {
                    let id = ids[(row * w + xx) as usize];
                    (id != 0 && !person(id)).then(|| pixels[(row * w + xx) as usize])
                })
            };
            for yy in start..y {
                // the pixel as far below the hole as this one is above its foot
                let mirror = y + (y - 1 - yy);
                let id = if mirror < h { ids[(mirror * w + x) as usize] } else { 0 };
                let source = match id {
                    0 => above,
                    id if person(id) => beside(&surf.pixels, mirror).unwrap_or(above),
                    _ => surf.pixels[(mirror * w + x) as usize],
                };
                let k = 40 + 25 * (yy - start) as u32 / len.max(1) as u32;
                surf.pixels[(yy * w + x) as usize] = shade(source, k);
            }
        }
    }
}

impl crate::game::Game {
    /// World position to position in the view, as last drawn.
    pub fn to_screen(&self, x: i32, y: i32, z: i32) -> (i32, i32) {
        self.view.xf.to_screen(x, y, z)
    }

    /// The world position (x, y) at height `z` under a view position.
    pub fn to_world(&self, sx: i32, sy: i32, z: i32) -> (i32, i32) {
        self.view.xf.to_world(sx, self.unflip_y(sy), z)
    }

    /// Is the view turned away from the original side?
    pub fn view_turned(&self) -> bool {
        self.view.xf.angle != 0.0
    }

    /// A direction meant on screen (0 = up, clockwise) as a direction in
    /// the world, with the view turned.
    pub fn unturn_dir(&self, dir: u8) -> u8 {
        (dir as i32 - 2 * self.view.xf.quarter()).rem_euclid(8) as u8
    }

    /// Turns the view by a quarter (+1 / -1), if that is switched on.
    pub fn turn_view(&mut self, by: i32) {
        if self.options.turn_view {
            self.turn.turn(by);
        }
    }

    /// The picture of a person seen with the view turned by `quarter`:
    /// the animation frame for the turned direction.
    pub fn person_frame(&mut self, it: &Item, quarter: i32) -> (u32, bool) {
        let flipped = it.flags & FLG_FLIPPED != 0;
        let (action, n, dir) = match self.actors.get(&it.id) {
            Some(m) => (m.shown().0, m.shown().1, m.dir),
            None => (crate::anim::STAND, 0, self.people.npc_dirs.get(&it.id).copied().unwrap_or(4)),
        };
        let dir = (dir as i32 + 2 * quarter).rem_euclid(8) as u8;
        match self.data.anims.action(it.shape, action).or_else(|| self.data.anims.action(it.shape, crate::anim::STAND)) {
            Some(a) if a.size > 0 => {
                let f = a.frame(dir, n.min(a.size - 1));
                (f.frame, f.flipped())
            }
            _ => (it.frame, flipped),
        }
    }
}
