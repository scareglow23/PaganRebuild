//! The running game: world state, actors, script processes.

use crate::actor::{MoveInput, Mover};
use crate::anim::AnimDat;
use crate::flex::Flex;
use crate::font::Font;
use crate::hash::{HashMap, HashSet};
use crate::map::{self, Item, MapData, Npc, WorldBox};
use crate::palette::Palette;
use crate::save;
use crate::shape::{self, Shapes};
use crate::usecode::Usecode;
use crate::view::{self, Camera, Painted, Surface, ViewOptions};

use std::error::Error;
use std::path::Path;

pub const AVATAR: u16 = 1;
/// The number the scripts let the Guardian speak under. No item has it:
/// he is only heard (his voice is SOUND/?666.FLX).
pub const GUARDIAN: u16 = 666;
/// The font his words are shown in: red, like the Avatar's, but always at
/// the top edge (the other readable colours belong to the people).
const GUARDIAN_FONT: usize = 6;

/// How an actor is drawn between its steps with the smooth movement option.
/// Only the picture: the actor itself stands where its last step put it.
pub(crate) enum Lerp {
    /// One move spread evenly over the time until the next step (jumps,
    /// climbing, blows, a stagger).
    Line { from: (f32, f32, f32), to: (i32, i32, i32), start: std::time::Instant, seconds: f32 },
    /// Walking or running. Each frame of these animations moves the actor
    /// by a different amount (the Avatar's walk 16 to 32 units in the same
    /// time), so a move spread over each frame on its own went on at a
    /// pace changing twice a step. Instead the drawn figure follows the
    /// positions the steps reached, one after the other, at the even pace
    /// of the whole animation. It stays about one frame behind (as before)
    /// and never ahead: behind it is only ground already walked on.
    /// Option "even walking"; without it walking is drawn as a `Line` too.
    Glide(Glide),
}

/// How a figure looks at a position on its way: the frame of its shape and
/// whether it is drawn mirrored.
pub(crate) type Pose = (u32, bool);

pub(crate) struct Glide {
    /// Where the figure is drawn.
    at: (f32, f32, f32),
    /// The positions still to be reached, the last one where the actor is,
    /// each with the pose the actor had there. The figure is drawn in the
    /// pose of the position it is going to: the actor stopping stands at
    /// once, and the figure, still on the last bit of its way in the
    /// standing pose, seemed to slide there.
    way: std::collections::VecDeque<((i32, i32, i32), Pose)>,
    /// The even pace, in world units per game tick.
    speed: f32,
    /// How far behind the actor the figure should be: the distance of one
    /// frame at that pace.
    lag: f32,
    /// When the actor's next step is due, if it walks on.
    due: std::time::Instant,
    /// When `at` was last brought up to date.
    last: std::time::Instant,
    /// Setting out, the figure waits until then: the head start the actor
    /// needs so that the figure, going evenly, never catches up with it
    /// (the frames of the animation move it unevenly; see
    /// `AnimAction::stride_slack`).
    hold_until: std::time::Instant,
    /// The closest the figure came to the actor of late: in the stretch of
    /// time running (since `stretch`) and in the one before.
    closest: f32,
    closest_before: f32,
    stretch: std::time::Instant,
}

/// The stretch of time the closest distance is taken over, in seconds:
/// longer than a step of the animation.
const STRETCH: f32 = 0.5;
/// How close to the actor the figure may come, as a share of the lag.
const MARGIN: f32 = 0.15;

/// Distance between two points in world units.
fn distance(a: (f32, f32, f32), b: (i32, i32, i32)) -> f32 {
    let (dx, dy, dz) = (b.0 as f32 - a.0, b.1 as f32 - a.1, b.2 as f32 - a.2);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

impl Glide {
    /// Brings the drawn figure along its way up to `now`.
    fn advance(&mut self, now: std::time::Instant) {
        // (not before the head start is over)
        let from = self.last.max(self.hold_until);
        if now <= from {
            return;
        }
        let dt = (now - from).as_secs_f32();
        self.last = now;
        // (30 ticks are a second)
        let mut left = self.speed * 30.0 * dt * self.pace(now);
        while let Some(&(next, _)) = self.way.front() {
            let d = distance(self.at, next);
            if d > left {
                let k = left / d;
                self.at = (self.at.0 + (next.0 as f32 - self.at.0) * k, self.at.1 + (next.1 as f32 - self.at.1) * k, self.at.2 + (next.2 as f32 - self.at.2) * k);
                break;
            }
            left -= d;
            self.at = (next.0 as f32, next.1 as f32, next.2 as f32);
            self.way.pop_front();
        }
        // how close it has come, for the pace from now on
        let behind = self.behind();
        self.closest = self.closest.min(behind);
        if now.saturating_duration_since(self.stretch).as_secs_f32() > STRETCH {
            (self.closest_before, self.closest, self.stretch) = (self.closest, behind, now);
        }
    }

    /// How much faster or slower than the even pace the figure goes now.
    /// It stays just behind the actor: going by the closest it came in the
    /// last half second, a touch faster when that was further than a small
    /// margin, a touch slower when it was closer. Not by the distance of
    /// the moment: that one jumps with every frame of the animation, and
    /// following it the pace swung by a tenth and more - at one and a half
    /// pixels a picture the figure then moved 1, 2, 2, 1, 3 pixels instead
    /// of 1 and 2 by turns, which shows as judder. And not by the average
    /// distance: with that one the figure caught up with the actor once a
    /// step and stood for a picture. Far behind (the game sped up with F4,
    /// or the picture held up) it hurries. Once the actor has stopped (its
    /// next step did not come in time) the figure closes up at once,
    /// within the time of a frame, instead of slowing down on the last bit.
    fn pace(&self, now: std::time::Instant) -> f32 {
        let behind = self.behind();
        let lag = self.lag.max(1.0);
        // (gentle: the closest distance is known half a second late)
        let mut pace = 1.0 + 0.05 * (self.closest.min(self.closest_before) - MARGIN * lag) / lag;
        if behind > 3.0 * lag {
            pace += (behind - 3.0 * lag) / lag;
        }
        // (with some room: the ticks do not come to the millisecond)
        if now > self.due + std::time::Duration::from_millis(20) {
            pace = pace.max(1.0).max(behind / lag);
        }
        pace.max(0.0)
    }

    /// The distance from the drawn figure to the actor along the way.
    fn behind(&self) -> f32 {
        let mut from = self.at;
        let mut d = 0.0;
        for &(p, _) in &self.way {
            d += distance(from, p);
            from = (p.0 as f32, p.1 as f32, p.2 as f32);
        }
        d
    }
}

impl Lerp {
    /// Where the actor is now.
    fn to(&self) -> (i32, i32, i32) {
        match self {
            Lerp::Line { to, .. } => *to,
            Lerp::Glide(g) => g.way.back().map_or((g.at.0.round() as i32, g.at.1.round() as i32, g.at.2.round() as i32), |w| w.0),
        }
    }

    /// The pose to draw the figure in while it is on its way (None: the
    /// actor's own).
    fn pose(&self) -> Option<Pose> {
        match self {
            Lerp::Line { .. } => None,
            Lerp::Glide(g) => g.way.front().map(|w| w.1),
        }
    }

    /// Where the actor is drawn right now, and whether the move is over.
    fn position(&mut self, now: std::time::Instant) -> ((i32, i32, i32), bool) {
        match self {
            Lerp::Line { from, to, start, seconds } => {
                let t = (now.duration_since(*start).as_secs_f32() / *seconds).min(1.0);
                let f = |a: f32, b: i32| (a + (b as f32 - a) * t).round() as i32;
                ((f(from.0, to.0), f(from.1, to.1), f(from.2, to.2)), t >= 1.0)
            }
            Lerp::Glide(g) => {
                g.advance(now);
                ((g.at.0.round() as i32, g.at.1.round() as i32, g.at.2.round() as i32), g.way.is_empty())
            }
        }
    }

    /// Where the actor is drawn right now, unrounded.
    fn exact(&mut self, now: std::time::Instant) -> (f32, f32, f32) {
        match self {
            Lerp::Glide(g) => {
                g.advance(now);
                g.at
            }
            Lerp::Line { from, to, start, seconds } => {
                // (unrounded: a camera following a climber by this went in
                // whole steps and stood still every few pictures)
                let t = (now.duration_since(*start).as_secs_f32() / *seconds).min(1.0);
                let f = |a: f32, b: i32| a + (b as f32 - a) * t;
                (f(from.0, to.0), f(from.1, to.1), f(from.2, to.2))
            }
        }
    }
}

/// Text shown above an item while its process lives.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Bark {
    pub pid: u16,
    pub item: u16,
    pub text: String,
}

/// What belongs to the picture and not to the world: how the view is
/// set, what the last picture showed (for the mouse and for effects laid
/// over it), and movements spread over the pictures between two ticks.
/// None of it is saved; a loaded game draws it anew.
pub struct ViewState {
    /// What the last frame showed, for mouse picking.
    pub(crate) painted: Vec<Painted>,
    /// Size of the view in pixels; decides how far the world is active.
    pub(crate) size: (i32, i32),
    /// Pixels of the view the smoothing leaves sharp: the visible patterned
    /// armour of the Avatar (empty: none). Made with every picture.
    pub(crate) sharp: Vec<bool>,
    /// View pixels per pixel of the original size (the zoom): above 1 the
    /// view is drawn larger and shown smaller.
    pub(crate) zoom: f32,
    /// While a menu or book covers the world (drawn at the original size),
    /// the world's own size and zoom: it is drawn as in play and scaled
    /// under the menu, so the zoom does not jump.
    pub(crate) under_menu: Option<((i32, i32), f32)>,
    /// Actors on their way from one animation step to the next: drawn at
    /// positions in between while the smooth option is on.
    pub(crate) lerps: HashMap<u16, Lerp>,
    /// Where the gliding camera is right now, and when it was last moved.
    pub(crate) cam_smooth: Option<((f32, f32, f32), std::time::Instant)>,
    /// The gliding camera's distance to what it follows in whole pixels of
    /// the view (across, down), as used for the last picture (see
    /// `pixel_steady`).
    pub(crate) cam_pixels: (i32, i32),
    /// The general light of the lighting as last drawn, and at which tick:
    /// it goes over smoothly to a new one (into a cave, through the day).
    pub(crate) ambient_now: Option<([f32; 3], u32)>,
    /// Whether the sun shone where the Avatar was in the last picture, and
    /// on which map (see `sky_here`).
    pub(crate) sky_was: Option<(usize, bool)>,
    /// Lights found covered by floor (see lighting.rs), on which map, and
    /// when (by item id).
    pub(crate) covered_seen: (usize, crate::hash::HashMap<u16, (bool, u32, (u32, i32, i32, i32))>),
    /// Things found in a room under a roof (see lighting.rs).
    pub(crate) rooms_seen: crate::lighting::RoomsSeen,
    /// The shadows of walls found out in the pictures before.
    pub(crate) shade_cache: crate::lighting::ShadeCache,
    /// How far the light of rooms has come in (0 outside, 1 in a house),
    /// and at which tick: it goes over smoothly when the Avatar goes in or out.
    pub(crate) room_light: (f32, u32),
    /// How fast the gliding camera is moving (world units per second).
    pub(crate) cam_vel: (f32, f32, f32),
    /// The camera's target as of the last picture, and since when it has
    /// been there.
    pub(crate) cam_target: Option<((f32, f32, f32), std::time::Instant)>,
    /// A camera ride of a script (`Camera::scrollTo`, as when a
    /// conversation begins) as the view shows it: from where the view was,
    /// to where it goes, since when, how long (seconds).
    pub(crate) cam_ride: Option<CamRide>,
    /// The camera over a jump of the one it follows (`Game::camera_on_figure`).
    pub(crate) cam_jump: Option<CamJump>,
    /// The view was on the Avatar a scene moves in the last picture; and
    /// when that began, how far the gliding camera was off him and since
    /// when (made up gently, see `view_centre`).
    pub(crate) cam_scene: bool,
    pub(crate) cam_settle: Option<((f32, f32, f32), std::time::Instant)>,
    /// Fine scrolling (on a camera ride): where the camera is exactly,
    /// unrounded; then how far (picture pixels across and down) it is
    /// beyond the picture drawn, and the world as drawn before the windows
    /// went over it: the graphics card shows the world shifted by that much
    /// (in the window's finer pixels).
    pub(crate) cam_exact: Option<(f32, f32, f32)>,
    pub(crate) fine: Option<(f32, f32)>,
    pub(crate) world_layer: Vec<u32>,
    /// When the program started: the blinking of the text cursor (name
    /// entry) is counted from it.
    pub(crate) blink_start: std::time::Instant,
    /// Screen-space position of the view's top left corner in the last frame.
    pub(crate) origin: (i32, i32),
    /// How the last picture was drawn: centre and turn (for converting
    /// between view and world positions).
    pub(crate) xf: crate::turnview::Xform,
    /// The item drawn at every pixel of the last picture (original view;
    /// index + 1, 0 where nothing is).
    pub(crate) pixel_ids: Vec<u32>,
    /// How strongly the Avatar's outline shows (silhouette.rs).
    pub(crate) outline: crate::silhouette::OutlineFade,
}

impl ViewState {
    fn new() -> ViewState {
        ViewState {
            painted: Vec::new(),
            size: (640, 400),
            sharp: Vec::new(),
            zoom: 1.0,
            under_menu: None,
            lerps: HashMap::default(),
            cam_smooth: None,
            cam_pixels: (0, 0),
            ambient_now: None,
            sky_was: None,
            covered_seen: (usize::MAX, HashMap::default()),
            rooms_seen: (usize::MAX, HashMap::default()),
            shade_cache: Default::default(),
            room_light: (0.0, 0),
            cam_vel: (0.0, 0.0, 0.0),
            cam_target: None,
            cam_ride: None,
            cam_jump: None,
            cam_scene: false,
            cam_settle: None,
            cam_exact: None,
            fine: None,
            world_layer: Vec::new(),
            blink_start: std::time::Instant::now(),
            origin: (0, 0),
            xf: crate::turnview::Xform { cam: (0, 0, 0), angle: 0.0, size: (640, 400) },
            pixel_ids: Vec::new(),
            outline: Default::default(),
        }
    }
}

/// The people of the game (the permanent NPCs, numbers below 256): what
/// the game's files and a savegame say about them, by their number.
pub struct People {
    /// Those that are not on a loaded map, with the map they wait on.
    pub(crate) npcs: Vec<Npc>,
    /// The way each of them faces.
    pub(crate) npc_dirs: HashMap<u16, u8>,
    /// Their four values (strength ...) as in the game's files.
    pub(crate) npc_stats: HashMap<u16, [u8; 4]>,
    /// Alignment byte and actor flags.
    pub(crate) npc_combat: HashMap<u16, (u8, u32)>,
}

pub struct Game {
    pub(crate) fixed: Flex,
    pub(crate) nonfixed: Flex,
    globs: Flex,
    pub maps: HashMap<usize, MapData>,
    pub cur_map: usize,

    /// Animation state of the actors that have moved so far.
    pub actors: HashMap<u16, Mover>,
    /// Ticks until the fallen Avatar gets up again.
    pub avatar_died: Option<u32>,
    /// Things destroyed by a script this tick: a script may still read
    /// them (a candle put out is destroyed, then its frame read to make
    /// the unlit one), as in the original, where they live on to the end
    /// of the tick.
    pub just_destroyed: crate::hash::HashMap<u16, crate::map::Item>,
    /// Tiles of the invisible path a thrown thing has shown, per map, with
    /// the tick they were shown (pathreveal.rs).
    pub revealed_path: crate::hash::HashMap<usize, crate::hash::HashMap<u16, u32>>,
    /// Townsfolk walking about in Tenebrae (option "passers-by").
    pub passersby: Vec<crate::passersby::Passer>,
    /// For every moving actor the items it touched after its last step,
    /// so that their "got hit" scripts run once per contact.
    pub touching: HashMap<u16, Vec<u16>>,
    pub mana: i32,
    /// Healing over time, hunger, practice, magic states (see vitals.rs).
    pub vitals: crate::vitals::Vitals,
    pub tick: u32,
    pub rng: map::Rng,

    /// The script machine: the scripts, their processes and values (vm.rs).
    pub scripts: crate::vm::Scripts,
    pub barks: Vec<Bark>,
    /// The guards at the palace door (option "palace_guards").
    pub palace: crate::palace_guards::PalaceGuards,
    /// Where the answers of the open conversation were drawn (top line)
    /// and how high each line is.
    ask_top: i32,
    ask_line: i32,
    /// Open conversation: the waiting process and the answers to pick from.
    pub ask: Option<(u16, Vec<String>)>,
    /// The answer picked with the keys or the gamepad (Enter takes it).
    pub ask_pick: Option<usize>,
    /// The player's own keys and gamepad buttons.
    pub bindings: crate::bindings::Bindings,
    /// Items taken out of the world by scripts, with where they were.
    pub ethereal: Vec<(u16, u16)>,
    /// Creatures that came out of a monster egg in sight, with the tick
    /// they appeared: they fade in (option "monster_fade").
    pub fade_ins: HashMap<u16, u32>,
    /// The Avatar ignores player input (cutscenes, conversations).
    pub stasis: bool,


    /// How the Avatar is drawn now (option "show armour").
    pub outfit: (crate::outfit::Look, crate::outfit::Helm, crate::outfit::Glow),
    /// The minimap's picture of the surroundings (option "minimap").
    pub minimap: crate::minimap::Minimap,
    /// Indices of the items in the active area.
    pub fast_items: Vec<usize>,
    pub pending_teleport: Option<(usize, crate::eggs::Destination)>,
    /// A gate to another map the Avatar walked into: the view fades to
    /// black first, then the teleport is carried out (eggs.rs).
    pub gate_teleport: Option<(usize, crate::eggs::Destination)>,
    /// Set after a teleport until the Avatar has left the teleporter.
    pub just_teleported: bool,

    /// Directions scripts make actors walk in this tick.
    pub inputs: HashMap<u16, MoveInput>,
    pub camera: crate::effects::CameraMode,

    /// Started with --cheat: the game's own debug functions are unlocked.
    pub cheat: bool,
    /// What the cheat keys F8 / F9 put on (it vanishes on the next press).
    pub cheat_worn: Vec<u16>,
    /// The Avatar walks on air (a spell).
    pub airwalk: bool,
    /// Game time at tick 0, in ticks.
    pub time_offset: u32,
    /// The way each walking actor follows (not saved; searched again).
    pub paths: HashMap<u16, crate::effects::Way>,
    /// The last way search of each walker: from where to where (on a
    /// 32 grid). The same search again finds nothing new - and one that
    /// finds no way can take a good part of a frame.
    pub path_tried: HashMap<u16, (i32, i32, i32, i32)>,
    /// Where each walker's last way search found no way to its goal (see
    /// `path::MAX_NODES_AGAIN`).
    pub path_misses: HashMap<u16, (i32, i32)>,
    /// Positions the walkers may still look at in this tick (see
    /// `path::NODES_PER_TICK`).
    pub path_budget: usize,
    /// For the way search under way: its limit (None: the usual one), and
    /// afterwards how many positions it looked at and whether it got there.
    pub path_limit: std::cell::Cell<Option<usize>>,
    pub path_used: std::cell::Cell<usize>,
    pub path_reached: std::cell::Cell<bool>,
    /// Game hour of the last round of schedule scripts, and whose turn it
    /// is in the current round (0: none running).
    pub sched_last_hour: u32,
    /// People whose schedule a script ran during the ceremony at the Great
    /// Pentacle, when it does nothing: run again once the scene is over.
    pub sched_after_scene: Vec<u16>,
    /// Sleeping until a time of day (sleep.rs): the hours the open choices
    /// lead to, and the hour chosen for the bed's script to set.
    pub sleep_menu: Option<Vec<Option<u32>>>,
    pub sleep_until: Option<u32>,
    pub sched_next: u16,
    /// The quest journal (option "journal", key T).
    pub journal: crate::journal::Journal,
    /// The spells learned so far (option "spell_notes", key N).
    pub spell_notes: crate::spellnotes::SpellNotes,
    /// The way to a place chosen on the map (option "guide", guide.rs).
    pub guide: crate::guide::Guide,
    /// The pictures of the map's parts for the large map (worldmap.rs).
    pub big_map: crate::minimap::Minimap,
    pub audio: crate::audio::Audio,
    /// The player asked for a new game; the main loop starts one.
    pub restart: bool,
    /// A new game that has not begun yet: when it begins (the name
    /// written), the start egg hatches (see `hatch_start_egg`).
    pub fresh_start: bool,
    /// The Avatar lies on the beach until the start egg's script lets him
    /// get up: the player cannot move him yet (not saved).
    pub waking: bool,
    pub options: crate::menu::Options,
    /// 'E', 'G' or 'F': language of the game data.
    pub language: char,
    /// A look script running on the side to find that name.
    pub(crate) name_probe: Option<crate::hover::NameProbe>,
    /// The game itself has begun (a name was given or a game loaded);
    /// before that there is no world behind the menus.
    pub started: bool,
    /// The player chose to leave.
    pub quit: bool,
    pub avatar_name: String,
    /// The turnable view (optional).
    pub turn: crate::turnview::TurnView,
    /// The windows, menus, books and other things on the screen for the player (ui.rs).
    pub ui: crate::ui::Ui,
    /// Who fights, and how the creatures stand to it (combat.rs).
    pub(crate) fights: crate::combat::Fights,
    /// The people of the game, by their number.
    pub(crate) people: People,
    /// What changes the whole picture: fades, earthquake, storm colours (effects.rs).
    pub(crate) screen: crate::effects::ScreenEffects,
    /// What the player has told the Avatar to do (controls.rs).
    pub(crate) orders: crate::controls::Orders,
    /// The view and what the last picture showed.
    pub view: ViewState,
    /// The game's own data from its files (gamedata.rs).
    pub data: crate::gamedata::GameData,
}

/// The language of the game's data, as its first letter (E, G, F ...).
/// The GOG version has a folder for each language (ENGLISH, GERMAN ...);
/// other versions keep the data in the game folder itself, whatever it is
/// called (ULTIMA8 ...): there the usecode file tells it (GUSECODE.FLX is
/// German; the German version has EUSECODE.FLX beside it as well).
fn language_of(lang_dir: &Path, uc_dir: &Path) -> char {
    const LANGUAGES: [&str; 5] = ["ENGLISH", "GERMAN", "FRENCH", "SPANISH", "JAPANESE"];
    let name = lang_dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_uppercase();
    if LANGUAGES.contains(&name.as_str()) {
        return name.chars().next().unwrap_or('E');
    }
    let mut found: Vec<char> = std::fs::read_dir(uc_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_ascii_uppercase))
        .filter_map(|n| n.strip_suffix("USECODE.FLX").filter(|l| l.len() == 1).and_then(|l| l.chars().next()))
        .collect();
    found.sort_by_key(|&c| (c == 'E', c));
    found.first().copied().unwrap_or('E')
}

impl Game {
    /// `lang_dir`: the language folder of the game (ENGLISH, GERMAN ...),
    /// or the game folder itself when the data lie in it directly.
    /// `sound`: open the sound devices (off for tests without a window).
    pub fn load(lang_dir: &Path, sound: bool) -> Result<Game, Box<dyn Error>> {
        let stat = lang_dir.join("STATIC");
        let open = |name: &str| Flex::open(&stat.join(name)).map_err(|e| format!("{name}: {e}"));

        // U8SAVE.000 is the state of the world at the start of a new game
        let save_path = lang_dir.join("SAVEGAME").join("U8SAVE.000");
        let mut save = save::read_savegame(&save_path).map_err(|e| format!("{}: {e}", save_path.display()))?;
        let mut member = |name: &str| -> Result<Flex, Box<dyn Error>> {
            let data = save.remove(name).ok_or(format!("{name} missing in {}", save_path.display()))?;
            Ok(Flex::from_bytes(data).map_err(|e| format!("{name}: {e}"))?)
        };
        let nonfixed = member("NONFIXED.DAT")?;
        let npcs = map::load_npcs(&member("ITEMCACH.DAT")?, &member("NPCDATA.DAT")?);
        let avatar = npcs.iter().find(|n| n.item.id == AVATAR).ok_or("the savegame has no Avatar")?;
        let cur_map = avatar.map;
        let start_mana = avatar.mana as i32;

        // the usecode file is named after the language: EUSECODE, GUSECODE ...
        let uc_dir = lang_dir.join("USECODE");
        let initial = language_of(lang_dir, &uc_dir);
        let uc_path = [format!("{initial}USECODE.FLX"), "EUSECODE.FLX".to_string()]
            .iter()
            .map(|n| uc_dir.join(n))
            .find(|p| p.is_file())
            .ok_or(format!("no usecode file in {}", uc_dir.display()))?;

        // font 0 is the usual one; the others are picked by number where needed
        let (font, fonts) = match Shapes::open(&stat.join("U8FONTS.FLX")) {
            Ok(mut f) => (f.get(0).map(Font::new), (0..16).map(|n| f.get(n).map(Font::new)).collect()),
            Err(_) => (None, Vec::new()),
        };

        let settings = crate::menu::load_settings();
        let mut game = Game {
            data: crate::gamedata::GameData {
                shapes: Shapes::open(&stat.join("U8SHAPES.FLX"))?,
                infos: shape::load_type_flags(&stat.join("TYPEFLAG.DAT"))?,
                pal: Palette::load(&stat.join("U8PAL.PAL"))?,
                anims: AnimDat::load(&stat.join("ANIM.DAT")).map_err(|e| format!("ANIM.DAT: {e}"))?,
                font,
                fonts,
                monsters: crate::combat::load_monsters(),
                weapon_overlays: open("WPNOVLAY.DAT")?,
                tables: crate::equip::Tables::load(),
                gump_shapes: Shapes::open(&stat.join("U8GUMPS.FLX"))?,
                gump_areas: std::fs::read(stat.join("GUMPAGE.DAT"))
                    .unwrap_or_default()
                    .chunks_exact(8)
                    .map(|r| std::array::from_fn(|i| i16::from_le_bytes([r[i * 2], r[i * 2 + 1]]) as i32))
                    .collect(),
                static_dir: stat.clone(),
            },
            ui: Default::default(),
            fixed: open("FIXED.DAT")?,
            nonfixed,
            globs: open("GLOB.FLX")?,
            people: People {
                npc_dirs: npcs.iter().map(|n| (n.item.id, n.dir)).collect(),
                npc_stats: npcs.iter().map(|n| (n.item.id, n.stats)).collect(),
                npc_combat: npcs.iter().map(|n| (n.item.id, (n.align, n.flags))).collect(),
                npcs,
            },
            avatar_died: None,
            just_destroyed: Default::default(),
            revealed_path: Default::default(),
            passersby: Vec::new(),
            touching: HashMap::default(),
            mana: start_mana,
            vitals: Default::default(),
            maps: HashMap::default(),
            cur_map,
            actors: HashMap::default(),
            tick: 0,
            rng: map::Rng(0x2F6E_2B1D),
            scripts: crate::vm::Scripts {
                usecode: Usecode::load(&uc_path).map_err(|e| format!("{}: {e}", uc_path.display()))?,
                procs: Vec::new(),
                next_pid: 16,
                strings: HashMap::default(),
                next_string: 0,
                lists: HashMap::default(),
                next_list: 0,
                warned: HashSet::default(),
            },
            barks: Vec::new(),
            palace: Default::default(),
            ask_top: 0,
            ask_line: 8,
            ask: None,
            ask_pick: None,
            bindings: crate::bindings::Bindings::load(),
            ethereal: Vec::new(),
            fade_ins: HashMap::default(),
            stasis: false,
            outfit: (crate::outfit::Look::Plain, crate::outfit::Helm::Plain, crate::outfit::Glow { head: false, body: false, arms: false, legs: false }),
            minimap: Default::default(),
            fast_items: Vec::new(),
            pending_teleport: None,
            gate_teleport: None,
            just_teleported: false,
            inputs: HashMap::default(),
            camera: crate::effects::CameraMode::Follow(AVATAR),
            cheat: false,
            cheat_worn: Vec::new(),
            airwalk: false,
            // a new game starts at eight in the morning
            time_offset: 8 * 27000,
            paths: HashMap::default(),
            path_tried: HashMap::default(),
            path_misses: HashMap::default(),
            path_budget: crate::path::NODES_PER_TICK,
            path_limit: std::cell::Cell::new(None),
            path_used: std::cell::Cell::new(0),
            path_reached: std::cell::Cell::new(false),
            sched_last_hour: 0,
            sched_after_scene: Vec::new(),
            sleep_menu: None,
            sleep_until: None,
            sched_next: 0,
            journal: Default::default(),
            spell_notes: Default::default(),
            guide: Default::default(),
            big_map: Default::default(),
            audio: crate::audio::Audio::new(&lang_dir.join("SOUND"), initial.to_ascii_uppercase(), sound, settings.0, settings.1.better_music, settings.1.album_music),
            restart: false,
            fresh_start: false,
            waking: false,
            options: settings.1,
            language: initial.to_ascii_uppercase(),
            name_probe: None,
            started: true,
            quit: false,
            avatar_name: "Avatar".to_string(),
            turn: crate::turnview::TurnView::default(),
            view: ViewState::new(),
            fights: Default::default(),
            orders: Default::default(),
            screen: crate::effects::ScreenEffects { storm_shown: 1, ..Default::default() },
        };
        game.data.mark_lying();
        game.load_map(cur_map);
        // the Avatar starts with an empty backpack
        game.map_mut().add(Item {
            shape: 529,
            parent: AVATAR,
            z: crate::equip::SLOT_BACKPACK,
            flags: crate::equip::FLG_EQUIPPED | crate::drag::FLG_CONTAINED,
            mapnum: cur_map as u16,
            ..Item::default()
        });
        let mut mover = Mover::new(game.people.npc_dirs.get(&AVATAR).copied().unwrap_or(4));
        mover.auto_stand = true;
        game.actors.insert(AVATAR, mover);
        game.cache_in();
        Ok(game)
    }

    pub fn map_exists(&self, n: usize) -> bool {
        self.fixed.get(n).is_some() || self.nonfixed.get(n).is_some()
    }

    /// Makes sure the map is loaded; NPCs standing on it move in.
    pub fn load_map(&mut self, n: usize) {
        if self.maps.contains_key(&n) {
            return;
        }
        let sources: Vec<&[u8]> = [&self.fixed, &self.nonfixed].iter().filter_map(|f| f.get(n)).collect();
        let here: Vec<Item> = self.people.npcs.iter().filter(|npc| npc.map == n).map(|npc| npc.item).collect();
        let mut map = MapData::build(&sources, &here, &self.globs, &self.data.infos);
        crate::mapfix::fix_map(n, &mut map, || MapData::build(&sources, &[], &self.globs, &self.data.infos));
        self.people.npcs.retain(|npc| npc.map != n);
        self.maps.insert(n, map);
    }

    /// A map as the game data make it, without its people (for where its
    /// fixed things belong).
    pub fn original_map(&self, n: usize) -> MapData {
        let sources: Vec<&[u8]> = [&self.fixed, &self.nonfixed].iter().filter_map(|f| f.get(n)).collect();
        MapData::build(&sources, &[], &self.globs, &self.data.infos)
    }

    /// The map the Avatar is on.
    /// Of German, French and English: the one for the game's language
    /// (English for any other).
    pub fn tr<T>(&self, [german, french, english]: [T; 3]) -> T {
        match self.language {
            'G' => german,
            'F' => french,
            _ => english,
        }
    }

    pub fn map(&self) -> &MapData {
        &self.maps[&self.cur_map]
    }

    pub fn map_mut(&mut self) -> &mut MapData {
        self.maps.get_mut(&self.cur_map).unwrap()
    }

    pub fn avatar(&self) -> Item {
        self.map().get(AVATAR).copied().unwrap_or_default()
    }

    /// Moves an actor to another position. The Avatar changes maps at the
    /// end of the tick; anyone else moves at once, from whatever map they
    /// are on (Beren, called by the townspeople, comes from his own map).
    pub fn teleport(&mut self, id: u16, map: usize, pos: (i32, i32, i32)) {
        if id == AVATAR {
            if map != self.cur_map {
                self.pending_teleport = Some((map, crate::eggs::Destination::Position(pos.0, pos.1, pos.2)));
            } else if let Some(idx) = self.map().index(id) {
                self.map_mut().place(idx, pos.0, pos.1, pos.2);
                // the view jumps along at once: what it leaves and enters
                // notices it right away, even if he is moved back before
                // the next tick (the Skull of Quakes)
                if matches!(self.camera, crate::effects::CameraMode::Follow(AVATAR)) {
                    self.update_fast_area();
                }
            }
            return;
        }
        let Some(from) = self.map_of(id) else { return };
        if from == map {
            if let Some(idx) = self.maps[&map].index(id) {
                self.maps.get_mut(&map).unwrap().place(idx, pos.0, pos.1, pos.2);
            }
            return;
        }
        if !self.map_exists(map) {
            return;
        }
        self.load_map(map);
        if from == self.cur_map {
            // gone from here: no more steps or scripts of its own here
            self.actors.remove(&id);
            self.view.lerps.remove(&id);
        }
        self.move_between_maps(id, from, map, pos);
    }

    /// A person (id below 256) wherever they are: on this map, on another
    /// loaded one, or still waiting on a map not loaded yet. With the map.
    pub fn actor_anywhere(&self, id: u16) -> Option<(usize, Item)> {
        if let Some(it) = self.map().get(id) {
            return Some((self.cur_map, *it));
        }
        if id == 0 || id >= 256 {
            return None;
        }
        if let Some((&n, it)) = self.maps.iter().find_map(|(n, m)| m.get(id).map(|it| (n, it))) {
            return Some((n, *it));
        }
        self.people.npcs.iter().find(|npc| npc.item.id == id).map(|npc| (npc.map, npc.item))
    }

    /// The map an actor is on (loading it if it is not loaded yet).
    fn map_of(&mut self, id: u16) -> Option<usize> {
        if self.map().index(id).is_some() {
            return Some(self.cur_map);
        }
        if let Some((&n, _)) = self.maps.iter().find(|(_, m)| m.index(id).is_some()) {
            return Some(n);
        }
        let n = self.people.npcs.iter().find(|npc| npc.item.id == id)?.map;
        self.load_map(n);
        self.maps[&n].index(id).is_some().then_some(n)
    }

    /// Moves an item and everything it carries from one loaded map to
    /// another, putting it into the world there. The contents get new ids
    /// on the new map; the item itself keeps its own.
    fn move_between_maps(&mut self, id: u16, from: usize, to: usize, pos: (i32, i32, i32)) {
        let src = &self.maps[&from];
        let Some(root) = src.index(id) else { return };
        // the item first, then the contents level by level (parents before children)
        let mut order = vec![root];
        let mut k = 0;
        while k < order.len() {
            let (this, parent) = (order[k], src.items[order[k]].id);
            if parent != 0 {
                order.extend(src.items.iter().enumerate().filter(|(j, it)| !it.gone && it.parent == parent && *j != this).map(|(j, _)| j));
            }
            k += 1;
        }
        let moving: Vec<Item> = order.iter().map(|&j| src.items[j]).collect();
        self.maps.get_mut(&from).unwrap().destroy(root);
        let dst = self.maps.get_mut(&to).unwrap();
        let mut new_ids: HashMap<u16, u16> = HashMap::default();
        for (k, mut it) in moving.into_iter().enumerate() {
            let old = it.id;
            it.fast = false;
            it.hatched = false;
            if k == 0 {
                (it.x, it.y, it.z, it.parent) = (pos.0, pos.1, pos.2, map::IN_WORLD);
            } else {
                it.parent = new_ids.get(&it.parent).copied().unwrap_or(it.parent);
                if !it.is_actor() {
                    it.id = 0;
                }
            }
            if it.is_actor() {
                // (for other items the field means something else)
                it.mapnum = to as u16;
            }
            let new = dst.add(it);
            new_ids.insert(old, new);
        }
    }

    /// Whether the Avatar keeps the last frame of an animation a script
    /// played on him, because that script still runs and is likely to
    /// play the next one (casting a spell: raise the hands, lift the
    /// focus, let go). Without it he dropped to his standing pose for a
    /// moment between them. Ends when the player moves him, the script
    /// ends, or after `SCRIPT_POSE_TICKS` without a new animation.
    fn script_pose(&self, mover: &mut crate::actor::Mover, moving: bool) -> bool {
        if mover.posed_by.is_empty() {
            return false;
        }
        let running = self.scripts.procs.iter().any(|p| mover.posed_by.contains(&p.pid) && !p.terminated);
        // the scripts done: a few ticks more, for the one they woke to
        // play the next animation
        let last = crate::actor::SCRIPT_POSE_TICKS;
        if !running && mover.posed_for < last - 4 {
            mover.posed_for = last - 4;
        }
        if moving || mover.posed_for >= last {
            mover.posed_by.clear();
            return false;
        }
        if !mover.busy() || !running {
            mover.posed_for += 1;
        }
        true
    }

    pub(crate) fn tick_actor(&mut self, id: u16, input: Option<MoveInput>) {
        let Some(mut mover) = self.actors.remove(&id) else { return };
        if let Some(idx) = self.map().index(id) {
            let mut it = self.map().items[idx];
            if it.in_world() {
                let map = &self.maps[&self.cur_map];
                let before = (it.x, it.y, it.z);
                let pose_of = |it: &Item| (it.frame, it.flags & crate::map::FLG_FLIPPED != 0);
                let pose_before = pose_of(&it);
                mover.in_scene = id == AVATAR && (self.stasis || self.script_pose(&mut mover, input.is_some()));
                if mover.tick(input, &mut it, map, &self.data.infos, &mut self.data.anims) {
                    // (option: the guards at the palace door hold him back)
                    if id == AVATAR && self.guards_bar_step(before, (it.x, it.y, it.z)) {
                        (it.x, it.y, it.z) = before;
                        self.palace.barred = true;
                    }
                    let after = (it.x, it.y, it.z);
                    let jump = (after.0 - before.0).abs().max((after.1 - before.1).abs()).max((after.2 - before.2).abs());
                    if self.options.smooth_camera && after != before && jump < 200 {
                        // glide there, starting from wherever the actor is
                        // drawn at this moment
                        let now = std::time::Instant::now();
                        let mut was = self.view.lerps.remove(&id).filter(|l| l.to() == before);
                        let shown = was.as_mut().map_or((before.0 as f32, before.1 as f32, before.2 as f32), |l| l.exact(now));
                        let seconds = mover.step_ticks() as f32 / 30.0;
                        let due = now + std::time::Duration::from_secs_f32(seconds);
                        let even = if self.options.even_walk { mover.walk_speed(it.shape, &mut self.data.anims) } else { None };
                        // the head start for the actor: what the frames
                        // can fall short of the even pace, and a margin
                        let lag_of = |speed: f32| speed * mover.step_ticks() as f32;
                        let hold = |speed: f32, slack: f32| now + std::time::Duration::from_secs_f32((slack + MARGIN * lag_of(speed)) / (speed * 30.0));
                        let lerp = match (even, was) {
                            // walking on: the next position joins the way
                            (Some((speed, slack)), Some(Lerp::Glide(mut g))) => {
                                // (it had caught up - he stood, turning: a
                                // head start anew)
                                if g.way.is_empty() {
                                    g.hold_until = hold(speed, slack);
                                    g.way.push_back((before, pose_before));
                                }
                                g.way.push_back((after, pose_of(&it)));
                                g.speed = speed;
                                g.lag = lag_of(speed);
                                g.due = due;
                                Lerp::Glide(g)
                            }
                            // setting out (or walking on from a jump): the
                            // way leads over the last position to the new one
                            (Some((speed, slack)), _) => Lerp::Glide(Glide {
                                at: shown,
                                way: [(before, pose_before), (after, pose_of(&it))].into_iter().collect(),
                                speed,
                                lag: lag_of(speed),
                                due,
                                last: now,
                                hold_until: hold(speed, slack),
                                // (as if it had kept its margin so far: the even pace to begin with)
                                closest: MARGIN * lag_of(speed),
                                closest_before: MARGIN * lag_of(speed),
                                stretch: now,
                            }),
                            // anything else: there until the next step is due
                            (None, _) => Lerp::Line { from: shown, to: after, start: now, seconds },
                        };
                        self.view.lerps.insert(id, lerp);
                    } else if after != before {
                        self.view.lerps.remove(&id);
                    }
                    let map = self.map_mut();
                    map.place(idx, it.x, it.y, it.z);
                    map.items[idx].frame = it.frame;
                    map.items[idx].flags = it.flags;
                    if after != before {
                        let force = crate::effects::hit_force(after.0 - before.0, after.1 - before.1, after.2 - before.2);
                        self.touch_items(id, force);
                    }
                }
                if let Some(running) = mover.footstep.take() {
                    // a frame marked "special": a footfall, or what the
                    // creature's kind does at this point of the animation
                    let action = mover.last_anim();
                    if !self.special_frame(&it, action) {
                        self.play_footstep(&it, running);
                    }
                }
                if mover.sfx != 0 {
                    let volume = self.sfx_volume(id);
                    self.audio.play_sfx(mover.sfx as i32, id, false, volume);
                    mover.sfx = 0;
                }
            }
        }
        self.actors.insert(id, mover);
        // an attack frame: does it reach someone?
        if let Some(range) = self.actors.get_mut(&id).and_then(|m| m.attack.take()) {
            if self.weapon_hit(id, range) {
                if let Some(m) = self.actors.get_mut(&id) {
                    m.hit_done = true;
                }
            }
        }
    }

    /// Runs the world for one game tick.
    pub fn step(&mut self, input: Option<MoveInput>) {
        self.tick = self.tick.wrapping_add(1);
        let avatar = self.avatar();
        crate::crash::note(crate::crash::Moment { map: self.cur_map, tick: self.tick, avatar: (avatar.x, avatar.y, avatar.z), language: self.language });
        self.just_destroyed.clear();
        if input.is_some() {
            // steering takes over from walking to what was clicked
            self.cancel_approach();
        }
        // the setting "storm colours" changed during a storm: at once
        if self.screen.storm_shown != self.options.storm {
            self.screen.storm_shown = self.options.storm;
            if self.screen.pal_transform == 3 {
                self.data.pal.set_transform(crate::palette::shown_transform(3, self.options.storm));
            }
        }
        // the way searches of this tick start afresh
        self.path_budget = crate::path::NODES_PER_TICK;
        self.tick_vitals();
        self.tidy_potions();
        self.keys_to_ring();
        self.tick_passersby();
        self.tick_journal();
        self.tick_guide();
        self.tick_approach();
        // the thing picked for "use" is let go once out of reach (or, in a
        // window, once that is closed)
        self.picked_in_reach();
        self.window_picked();
        self.tick_auto_climb();
        self.tick_click_fight();
        let ids: Vec<u16> = self.actors.keys().copied().collect();
        for id in ids {
            // scripts steer first, then the player
            let scripted = self.inputs.get(&id).copied();
            let input = scripted.or(if id == AVATAR && self.player_in_control() { input } else { None });
            if let Some(m) = self.actors.get_mut(&id) {
                m.careful = scripted.is_some();
                m.player_walk = id == AVATAR && scripted.is_none() && input.is_some();
            }
            self.tick_actor(id, input);
        }
        self.tick_palace_guards();
        if self.tick % 4 == 1 {
            self.update_fast_area();
            // (the clearing egg's scripts have run: its floor gap is filled)
            let n = self.cur_map;
            crate::mapfix::fix_wiped(n, self.map_mut());
            self.close_far_gumps();
        }
        self.hatch_eggs();
        self.run_scheduler();
        self.run_combat();
        self.run_processes();
        self.gate_fade_done();
        self.apply_teleport();
        self.tick_effects();
        self.place_sounds();
        if self.tick.is_multiple_of(30) {
            // looping sounds end when their source is out of range
            let Game { audio, maps, cur_map, .. } = self;
            let map = &maps[cur_map];
            audio.stop_loops(|obj| obj == 0 || map.get(obj).is_some_and(|it| it.fast));
        }
        let tick = self.tick;
        let mut scripted = Vec::new();
        let Game { data: crate::gamedata::GameData { shapes, infos, .. }, maps, rng, cur_map, .. } = self;
        map::animate(&mut maps.get_mut(cur_map).unwrap().items, infos, shapes, tick, rng, &mut scripted);
        // candles, drips ...: their script picks the frame
        for id in scripted {
            self.call_event(id, 2, &[]);
        }
    }

    /// With a menu or book open and a zoom other than 100 %: draws the world
    /// at its zoom with the covering windows left out, scales it to `surf`
    /// and draws those windows on top. False if there is nothing to do.
    fn draw_world_under_menu(&mut self, surf: &mut Surface, opts: &mut ViewOptions, roofs_always: bool) -> bool {
        let Some(((w, h), zoom)) = self.view.under_menu else { return false };
        if (w, h) == (surf.width, surf.height) || w <= 0 || h <= 0 {
            return false;
        }
        let mut world = Surface::new(w, h);
        let size = (self.view.size, self.view.zoom);
        let menu = self.ui.menu.take();
        let slots = self.ui.slot_menu.take();
        let reader = self.ui.reader.take();
        let title = self.ui.title.take();
        // (the large map too: drawn with the world and scaled down with it,
        // its writing lost pixels and the smoothing blurred it)
        let worldmap = self.ui.worldmap.take();
        self.view.under_menu = None;
        (self.view.size, self.view.zoom) = ((w, h), zoom);
        self.draw(&mut world, opts, roofs_always);
        (self.view.size, self.view.zoom) = size;
        self.view.under_menu = Some(((w, h), zoom));
        self.ui.menu = menu;
        self.ui.slot_menu = slots;
        self.ui.reader = reader;
        self.ui.title = title;
        self.ui.worldmap = worldmap;
        // nearest pixel, the menu dims it anyway
        for y in 0..surf.height {
            let sy = (y * h / surf.height) as usize;
            for x in 0..surf.width {
                let sx = (x * w / surf.width) as usize;
                surf.pixels[(y * surf.width + x) as usize] = world.pixels[sy * w as usize + sx];
            }
        }
        self.draw_reader(surf);
        self.draw_worldmap(surf);
        self.draw_menu(surf);
        self.draw_slot_menu(surf);
        self.draw_title(surf);
        self.draw_notice(surf);
        true
    }

    /// What the Avatar says and the answers he can give, above his head.
    /// Drawn over open windows (a backpack beside him would hide the
    /// start of a line), as words are on top in the original.
    fn draw_avatar_words(&mut self, surf: &mut Surface) {
        let ts = self.text_scale();
        let Some(avatar) = self.map().get(AVATAR).copied() else { return };
        let height = self.data.infos.get(avatar.shape as usize).map_or(0, |si| si.z * 8);
        let (ax, ay) = self.view.xf.to_screen(avatar.x, avatar.y, avatar.z);
        let head = ay - height - 8;
        let Some(font) = self.data.font_or_plain(6) else { return };
        let pal = &self.data.pal;
        for bark in self.barks.iter().filter(|b| b.item == AVATAR && b.pid != 0 && avatar.in_world()) {
            font.draw_centered_at(surf, &bark.text, ax, head, (180.0 * ts) as i32, pal, ts);
        }
        // answers of an open conversation, numbered, above the Avatar
        // like what the others say above themselves
        if let Some((_, choices)) = &self.ask {
            let lh = font.height_at(ts);
            let total = choices.len() as i32 * lh;
            let top = (head - total).clamp(2, (surf.height - total - 4).max(2));
            self.ask_top = top;
            self.ask_line = lh;
            // the one picked with the keys or the pad: in yellow (the colour
            // things speak in) with the gold stud of the menus before it
            // (the game's fonts have no "<" or ">", which marked it before
            // and stayed unseen)
            let picked_font = self.data.font_or_plain(8).unwrap_or(font);
            for (i, c) in choices.iter().enumerate() {
                let line = format!("{}. {}", i + 1, c.trim());
                let picked = self.ask_pick == Some(i);
                let f = if picked { picked_font } else { font };
                let w = f.width_at(&line, ts);
                let x = (ax - w / 2).clamp(12, (surf.width - w - 2).max(12));
                let y = top + i as i32 * lh;
                f.draw_at(surf, &line, x, y, pal, ts);
                if picked {
                    crate::menu::draw_stud(surf, x - 7, y + lh / 2, true, true);
                }
            }
        }
    }

    /// The pictures (frame, flipped) of the people near `centre` as seen
    /// from the turned side, by item index.
    fn turned_people(&mut self, (cx, cy): (i32, i32), quarter: i32) -> HashMap<usize, (u32, bool)> {
        let near: Vec<(usize, Item)> = self.map().items.iter().enumerate()
            .filter(|(_, it)| it.is_actor() && it.in_world() && (it.x - cx).abs() < 4096 && (it.y - cy).abs() < 4096)
            .map(|(i, it)| (i, *it))
            .collect();
        let mut people = HashMap::default();
        for (i, it) in near {
            people.insert(i, self.person_frame(&it, quarter));
        }
        people
    }

    /// Creatures fading in (item index, opacity).
    fn fading_items(&self) -> Vec<(usize, u32)> {
        self.fade_ins.keys().filter_map(|&id| Some((self.map().index(id)?, self.fade_in_alpha(id)?))).collect()
    }

    /// Where the view lies around the camera point `cam` in a picture of
    /// `size` (for what is clicked); the test commands that play without
    /// drawing set it so too, as a window would.
    pub fn place_view(&mut self, cam: (i32, i32, i32), size: (i32, i32)) {
        self.view.origin = view_origin(cam, size);
        self.view.xf.cam = cam;
        self.view.xf.size = size;
    }

    /// Draws the view centred on the Avatar.
    pub fn draw(&mut self, surf: &mut Surface, opts: &mut ViewOptions, roofs_always: bool) {
        self.dress_avatar();
        self.view.fine = None;
        if self.title_covers_view() {
            // no world behind a movie, or before the game has begun
            surf.pixels.fill(0);
            self.draw_menu(surf);
            self.draw_slot_menu(surf);
            self.draw_title(surf);
            self.draw_notice(surf);
            return;
        }
        if self.draw_world_under_menu(surf, opts, roofs_always) {
            return;
        }
        // actors between two steps are shown on their way
        let mut moved = self.place_between_steps();

        let avatar = self.avatar();
        let (cx, cy, cz) = self.view_centre();
        // (after the camera: it stays where it is)
        self.align_gesture_feet(&mut moved);
        // the view turned to another side (optional), smoothly from one to the next
        self.turn.settle();
        let angle = if self.options.turn_view { self.turn.angle() } else { 0.0 };
        let xf = crate::turnview::Xform { cam: (cx, cy, cz), angle, size: (surf.width, surf.height) };
        let quarter = xf.quarter();
        // the weapon in the Avatar's hand, for the direction he is seen in
        let av_dir = self.actors.get(&AVATAR).map(|m| m.dir);
        let overlay = self.weapon_overlay_for(av_dir.map(|d| (d as i32 + 2 * quarter).rem_euclid(8) as u8));
        let av_index = self.map().index(AVATAR);
        // people are seen from the turned side
        let people = if angle != 0.0 { self.turned_people((cx, cy), quarter) } else { HashMap::default() };
        // lamps and fires (optional lighting)
        let lighting = self.options.lighting;
        let lights = if lighting { Some(self.lights(&xf)) } else { None };
        // under the open sky (for shadows and the general light), and the time of day
        let sky = (self.options.shadows || lighting) && self.sky_here(avatar.x, avatar.y);
        let hour = (self.tick.wrapping_add(self.time_offset) / 30 % (24 * 900)) as f32 / 900.0;
        let outside = self.ambient_light(crate::lighting::ambient(hour, sky));
        let look = crate::lighting::Look::by_day(outside);
        // in a house under the open sky: the rooms' own light, eased in and out
        let in_house = lighting && sky && !roofs_always && roof_above(self.map(), &self.data.infos, &avatar).is_some();
        let room_k = self.room_light(in_house);
        let inner = crate::lighting::indoor(outside);
        let room_look = (room_k > 0.01).then(|| crate::lighting::Look::by_day([0, 1, 2].map(|c| outside[c] + (inner[c] - outside[c]) * room_k)));
        let ts = self.text_scale();
        let name_ts = self.name_scale();
        self.begin_hover_label();
        // creatures from monster eggs in sight fade in
        opts.fading = self.fading_items();
        // the Avatar climbing onto a ledge is painted in front of it
        let climbing = self.actors.get(&AVATAR).filter(|m| m.busy() && (crate::anim::CLIMB_FIRST..=crate::anim::CLIMB_LAST).contains(&m.last_anim()));
        let climbing = climbing.map(|m| (m.dir, m.anim_start().map_or(avatar.z, |s| s.2)));
        opts.climbing = climbing.and_then(|(dir, from)| Some((self.map().index(AVATAR)?, dir, from)));
        opts.plain_floor = self.options.lighting;
        let Game { data: crate::gamedata::GameData { shapes, infos, pal, .. }, maps, cur_map, turn, view: ViewState { pixel_ids, rooms_seen, shade_cache, .. }, .. } = self;
        let map = &maps[cur_map];

        // hide roofs (and everything above them) while the Avatar is below one
        opts.z_limit = if roofs_always { None } else { roof_above(map, infos, &avatar) };

        // An invisible Avatar is shown faintly while the player moves him
        // (potion, scroll), but not at all in a scene: there the scripts
        // hide him on purpose (burnt to pieces, carried off by a spell).
        let saved_hide = opts.hide;
        if self.stasis && avatar.flags & crate::map::FLG_INVISIBLE != 0 && opts.hide == 0 {
            opts.hide = AVATAR;
        }
        let cam = Camera { x: cx, y: cy, z: cz };
        self.view.painted = if angle == 0.0 {
            if self.options.turn_view {
                // get the turned models of the surroundings ready, a few per picture
                // (by time: after a map change every model is new, and 30
                // of them at once made the first pictures there stumble)
                turn.prepare(&map.items, infos, shapes, (cx, cy, cz), std::time::Duration::from_millis(2));
            }
            let overlay = overlay.and_then(|(shape, frame, dx, dy)| Some(view::Overlay { index: av_index?, shape, frame, dx, dy }));
            view::render(surf, &cam, &map.items, infos, shapes, pal, opts, overlay.as_ref(), pixel_ids)
        } else {
            let lookup = |it: &Item, _q: i32| -> (u32, bool) {
                map.index(it.id).and_then(|i| people.get(&i).copied()).unwrap_or((it.frame, it.flags & crate::map::FLG_FLIPPED != 0))
            };
            let scene = crate::turnview::Scene {
                items: &map.items,
                infos,
                pal,
                z_limit: opts.z_limit,
                show_editor_items: opts.show_editor_items,
                hide: opts.hide,
                person_frame: &lookup,
                overlay: overlay.and_then(|(shape, frame, dx, dy)| Some((av_index?, shape, frame, dx, dy))),
                see_through: av_index,
                outline: self.options.avatar_outline != 0,
            };
            turn.render(surf, &xf, &scene, shapes)
        };
        opts.hide = saved_hide;
        self.view.origin = view_origin((cam.x, cam.y, cam.z), (surf.width, surf.height));
        self.view.xf = xf;
        // shadows (optional), under the open sky (not in a cellar or cave), in the view as in the original (not turned)
        if self.options.shadows && angle == 0.0 && sky {
            // the light as the time of day has it
            crate::shadows::apply(surf, pixel_ids, &self.view.painted, map, infos, shapes, crate::shadows::Sun::at(hour));
        }
        if let Some(lights) = &lights {
            // what is at each pixel: what gives the light keeps its own
            // colours, how high things stand (turned too: else the lamps
            // of the hall below shone through the palace roof)
            let ids: &[u32] = if angle == 0.0 { pixel_ids } else { turn.ids() };
            // what is in a room under a roof (for the general light of the
            // rooms), only under the open sky
            let rooms = if angle == 0.0 && sky { crate::lighting::rooms(&self.view.painted, map, *cur_map, infos, rooms_seen) } else { Vec::new() };
            // walls cast shadows (only known for the view as in the original)
            let to_world = |sx: i32, sy: i32, z: i32| xf.to_world(sx, sy, z);
            let shadows = (angle == 0.0 && self.options.lamp_shadows).then(|| crate::lighting::Shadows { sights: crate::lighting::sights(map, infos, lights), to_world: &to_world, anchor: xf.to_screen(0, 0, 0), cache: shade_cache });
            // where each thing painted stands in the picture (for the
            // height of each pixel of it), only with lava or fire about
            let origins: Vec<(i32, i32)> = if angle == 0.0 && lights.iter().any(|l| l.soft) {
                let mut o = vec![(i32::MIN, 0); map.items.len()];
                for p in &self.view.painted {
                    if let Some(slot) = o.get_mut(p.index) {
                        *slot = (p.sx, p.sy);
                    }
                }
                o
            } else {
                Vec::new()
            };
            crate::lighting::apply(surf, &lights[..], look, ids, &map.items, infos, &rooms, room_look.filter(|_| !rooms.is_empty()), &origins, shadows);
        }

        // the way to the place chosen (option "map with guide")
        if self.options.guide {
            crate::guide::draw_marks(surf, &self.guide, map, infos, pixel_ids, &xf, self.tick);
        }

        // speech above the speakers (and the name of what is under the pointer)
        self.draw_barks(surf, &xf, ts, name_ts);
        // upside down the words turn with the world, as before
        if self.screen.inverted {
            self.draw_avatar_words(surf);
        }
        self.mark_sharp(surf.width, surf.height, av_index);
        self.draw_avatar_outline(surf, av_index);
        self.draw_hidden_things(surf);
        self.draw_puzzle_spots(surf);
        self.draw_revealed_path(surf);
        if self.options.modern_controls {
            self.draw_show_all(surf);
            self.draw_hover(surf);
            self.draw_picked(surf);
        }
        self.draw_health_bars(surf);
        // the real positions back
        for (idx, pos, frame, flags) in moved {
            let it = &mut self.map_mut().items[idx];
            (it.x, it.y, it.z, it.frame, it.flags) = (pos.0, pos.1, pos.2, frame, flags);
        }
        if self.screen.inverted {
            surf.flip_rows();
        }
        // fine scrolling: the world as drawn, and how far beyond it the
        // camera is exactly (not with the view turned or upside down)
        if let Some(c) = self.view.cam_exact.filter(|_| angle == 0.0 && !self.screen.inverted) {
            let across = (c.0 - c.1) / 4.0 - crate::sorter::figure_sx(cx, cy) as f32;
            let down = (c.0 + c.1) / 8.0 - c.2 - crate::sorter::figure_sy(cx, cy, cz) as f32;
            if across != 0.0 || down != 0.0 {
                self.view.world_layer.clone_from(&surf.pixels);
                self.view.fine = Some((across, down));
            }
        }
        self.ui.minimap_area = None;
        if self.options.minimap {
            self.draw_minimap(surf, angle, opts.z_limit);
        }
        self.draw_status(surf);
        self.draw_gumps(surf);
        self.draw_window_barks(surf);
        if !self.screen.inverted {
            self.draw_avatar_words(surf);
        }
        self.draw_use_menu(surf);
        self.end_hover_label();
        self.draw_drag(surf);
        self.draw_reader(surf);
        self.draw_slider(surf);
        self.draw_fade(surf);
        self.draw_target_prompt(surf);
        self.draw_worldmap(surf);
        self.draw_menu(surf);
        self.draw_slot_menu(surf);
        self.draw_title(surf);
        self.draw_notice(surf);
    }

    /// With the smooth camera: actors between two steps are put where they
    /// are on their way, in the pose that belongs there. Returns the real
    /// positions, frames and flags, to be put back after drawing.
    fn place_between_steps(&mut self) -> Vec<(usize, (i32, i32, i32), u32, u16)> {
        let mut moved = Vec::new();
        if !self.options.smooth_camera || self.ui.menu.is_some() {
            self.view.lerps.clear();
            return moved;
        }
        let now = std::time::Instant::now();
        let lerps = std::mem::take(&mut self.view.lerps);
        for (id, mut l) in lerps {
            let (pos, done) = l.position(now);
            let Some(idx) = self.map().index(id) else { continue };
            let it = &mut self.map_mut().items[idx];
            let to = l.to();
            if (it.x, it.y, it.z) != to {
                continue; // moved by something else in the meantime
            }
            if !done {
                moved.push((idx, to, it.frame, it.flags));
                (it.x, it.y, it.z) = pos;
                if let Some((frame, flipped)) = l.pose() {
                    it.frame = frame;
                    it.flags = if flipped { it.flags | crate::map::FLG_FLIPPED } else { it.flags & !crate::map::FLG_FLIPPED };
                }
                self.view.lerps.insert(id, l);
            }
        }
        moved
    }

    /// The Avatar's spell gesture of lifting the focus (animation 30) has
    /// its feet drawn 4 to 5 pixels aside from the casting pose it starts
    /// and ends with, looking half of the eight ways (an inexactness of the
    /// original pictures): stepping into it he seemed to make a little side
    /// step. While he plays it he is drawn shifted so that the feet stay
    /// where they were. Only for drawing; like `place_between_steps` the
    /// real position goes into `moved` to be put back.
    fn align_gesture_feet(&mut self, moved: &mut Vec<(usize, (i32, i32, i32), u32, u16)>) {
        const GESTURE: u32 = 30;
        if self.view_turned() {
            return;
        }
        let Some(m) = self.actors.get(&AVATAR) else { return };
        let (anim, _) = m.shown();
        let dir = m.dir;
        if anim != GESTURE || !m.busy() {
            return;
        }
        let Some(idx) = self.map().index(AVATAR) else { return };
        let it = self.map().items[idx];
        let Some(action) = self.data.anims.action(it.shape, GESTURE) else { return };
        let pose = action.frame(dir, 0).frame;
        let middle = action.frame(dir, action.size / 2).frame;
        if it.frame == pose {
            return;
        }
        let Some(shape) = self.data.shapes.original(it.shape) else { return };
        // the middle of the feet (the lowest rows), from the frame's origin
        let feet = |n: u32| -> Option<f32> {
            let f = shape.frames.get(n as usize)?;
            let (mut sum, mut count) = (0i32, 0i32);
            for y in (f.height - 8).max(0)..f.height {
                for x in 0..f.width {
                    if f.pixels[(y * f.width + x) as usize] != crate::shape::TRANSPARENT {
                        sum += x - f.xoff;
                        count += 1;
                    }
                }
            }
            (count > 0).then(|| sum as f32 / count as f32)
        };
        let (Some(a), Some(b)) = (feet(pose), feet(middle)) else { return };
        let mut dx = (a - b).round() as i32;
        if it.flags & crate::map::FLG_FLIPPED != 0 {
            dx = -dx;
        }
        if dx == 0 {
            return;
        }
        if !moved.iter().any(|e| e.0 == idx) {
            moved.push((idx, (it.x, it.y, it.z), it.frame, it.flags));
        }
        // a screen pixel to the right is (x - y) / 4 one more
        let item = &mut self.map_mut().items[idx];
        item.x += 2 * dx;
        item.y -= 2 * dx;
    }

    /// Speech above the speakers, and the name of what is under the
    /// pointer (`ts`, `name_ts`: their text sizes).
    fn draw_barks(&self, surf: &mut Surface, xf: &crate::turnview::Xform, ts: f32, name_ts: f32) {
        let Some(font) = &self.data.font else { return };
        let (fonts, pal, infos, map) = (&self.data.fonts, &self.data.pal, &self.data.infos, self.map());
        for bark in &self.barks {
            if bark.item == GUARDIAN {
                // the Guardian is nowhere to be seen: his words at the top edge
                let font = fonts.get(GUARDIAN_FONT).and_then(|f| f.as_ref()).unwrap_or(font);
                let width = (surf.width * 3 / 4).max(120);
                let lines = font.wrap_at(&bark.text, width, ts).len().max(1) as i32;
                font.draw_centered_at(surf, &bark.text, surf.width / 2, 6 + lines * font.height_at(ts), width, pal, ts);
                continue;
            }
            if bark.item == AVATAR && bark.pid != 0 {
                continue; // over the windows (draw_avatar_words)
            }
            let Some(it) = map.get(bark.item) else { continue };
            if !it.in_world() {
                continue; // in a container: shown over its window (draw_window_barks)
            }
            let height = infos.get(it.shape as usize).map_or(0, |si| si.z * 8);
            let (sx, sy) = xf.to_screen(it.x, it.y, it.z);
            // someone far outside the view: not at the edge
            if bark.pid != 0 && bark.item != AVATAR
                && (sx < 0 || sx >= surf.width || sy < 0 || sy - height >= surf.height)
            {
                continue;
            }
            let sy = sy - height - 8;
            // Who speaks decides the colour, as in the original: the
            // Avatar red, things yellow, people one of three colours.
            let colour = match bark.item {
                AVATAR => 6,
                id if id > 256 => 8,
                id => [0, 5, 7][id as usize % 3],
            };
            let font = fonts.get(colour).and_then(|f| f.as_ref()).unwrap_or(font);
            // (pid 0: the name of what is under the pointer, in its own size)
            let ts = if bark.pid == 0 { name_ts } else { ts };
            font.draw_centered_at(surf, &bark.text, sx, sy, (180.0 * ts) as i32, pal, ts);
        }
    }

    /// While a script waits for the player to pick a target.
    fn draw_target_prompt(&self, surf: &mut Surface) {
        if self.ui.targeting.is_none() {
            return;
        }
        let text = self.tr([
            "Ziel w\u{84}hlen (Rechtsklick bricht ab)",
            "Choisir une cible (clic droit pour annuler)",
            "Select a target (right click cancels)",
        ]);
        if let Some(font) = &self.data.font {
            font.draw_centered_at(surf, text, surf.width / 2, surf.height - 8, surf.width - 40, &self.data.pal, self.text_scale());
        }
    }

    /// With the smoothing on: which pixels of the picture just drawn show
    /// the Avatar's patterned armour (chain mail), so that the smoothing
    /// leaves them as they are - it would blur the rings.
    fn mark_sharp(&mut self, w: i32, h: i32, av_index: Option<usize>) {
        self.view.sharp.clear();
        let (body, head) = (crate::outfit::patterned(self.outfit.0), crate::outfit::helm_patterned(self.outfit.1));
        if !self.options.xbr() || !(body || head) {
            return;
        }
        let Some(av) = av_index else { return };
        let Some(p) = self.view.painted.iter().find(|p| p.index == av).map(|p| crate::view::Painted { ..*p }) else { return };
        let Some(shape) = self.data.shapes.original(p.shape) else { return };
        let Some(f) = shape.frames.get(p.frame as usize) else { return };
        let turned = self.view_turned();
        self.view.sharp.resize((w * h) as usize, false);
        let helmet: crate::hash::HashSet<usize> =
            if head { crate::outfit::head_pixels(f, p.frame).unwrap_or_default().into_iter().collect() } else { Default::default() };
        for row in 0..f.height {
            let y = p.sy - f.yoff + row;
            if y < 0 || y >= h {
                continue;
            }
            for col in 0..f.width {
                let i = (row * f.width + col) as usize;
                if !((body && crate::outfit::is_tunic(f.pixels[i])) || helmet.contains(&i)) {
                    continue;
                }
                let x = if p.flipped { p.sx + f.xoff - 1 - col } else { p.sx - f.xoff + col };
                if x < 0 || x >= w {
                    continue;
                }
                // only where he is seen, not where something stands in front
                let shown = if turned {
                    self.turn.pick(x, y, None) == Some(av)
                } else {
                    self.view.pixel_ids.get((y * w + x) as usize) == Some(&(av as u32 + 1))
                };
                if shown {
                    self.view.sharp[(y * w + x) as usize] = true;
                }
            }
        }
    }

    /// Tells the helmet (outfit.rs) the Avatar's pictures of falling, lying
    /// and getting up: those of the animations "die" and "stand up".
    pub fn note_fallen_frames(&mut self) {
        let anims = &mut self.data.anims;
        crate::outfit::note_fallen_frames(|| {
            let mut frames = std::collections::BTreeSet::new();
            for action in [crate::anim::DIE, crate::anim::STAND_UP] {
                let Some(a) = anims.action(crate::outfit::AVATAR_SHAPE, action) else { continue };
                for dir in 0..8 {
                    for n in 0..a.size {
                        frames.insert(a.frame(dir, n).frame);
                    }
                }
            }
            frames
        });
    }

    /// Option "show armour": the Avatar's pictures in the colours of the
    /// body armour he wears; made anew only when that changes.
    fn dress_avatar(&mut self) {
        use crate::outfit::{self, Look, AVATAR_SHAPE};
        self.note_fallen_frames();
        let look = match self.equipped(AVATAR, 4) {
            Some(it) if self.options.show_armour => outfit::look_of(it.shape, it.frame),
            _ => Look::Plain,
        };
        let helm = match self.equipped(AVATAR, 3) {
            Some(it) if self.options.show_helm => outfit::helm_of(it.shape, it.frame),
            _ => outfit::Helm::Plain,
        };
        // the magic pieces he wears glow (option "magic glow")
        let mut glow = outfit::Glow::default();
        if self.options.magic_glow {
            for slot in [2, 3, 4, 5] {
                if let Some(it) = self.equipped(AVATAR, slot) {
                    outfit::add_glow(&mut glow, it.shape);
                }
            }
        }
        if (look, helm, glow) == self.outfit {
            return;
        }
        self.outfit = (look, helm, glow);
        let cloth = match look {
            Look::Cloth(n) => self.data.shapes.original(outfit::CLOTHES_SHAPE).map_or(Vec::new(), |s| outfit::cloth_colours(&s, n)),
            _ => Vec::new(),
        };
        let dressed = match (look, helm, self.data.shapes.original(AVATAR_SHAPE)) {
            (Look::Plain, outfit::Helm::Plain, _) if !glow.any() => None,
            (_, _, None) => None,
            (_, _, Some(orig)) => Some(std::rc::Rc::new(outfit::dress(&orig, look, helm, glow, &self.data.pal, &cloth))),
        };
        self.data.shapes.replace(AVATAR_SHAPE, dressed);
        // the turned view keeps models of the pictures it has drawn
        self.turn.forget_models();
    }

    /// Size factor for the text in the world (option "text size"): as in
    /// the original it is drawn in view pixels and so shrinks with the
    /// zoom; otherwise it keeps about its size on the screen. Always a
    /// whole factor (at least 1): in-between factors look washed out.
    /// Size of the name of what is under the pointer (option "names on hover").
    pub fn name_scale(&self) -> f32 {
        let n = self.options.hover_names.min(crate::menu::NAME_SIZES.len() - 1);
        (crate::menu::NAME_SIZES[n] * self.view.zoom).round().max(n as f32).max(1.0)
    }

    pub fn text_scale(&self) -> f32 {
        let f = crate::menu::TEXT_SIZES[self.options.text_size.min(crate::menu::TEXT_SIZES.len() - 1)];
        if f == 0.0 {
            return 1.0;
        }
        (f * self.view.zoom).round().max(1.0)
    }

    /// The answer shown at a view position, if a conversation is open.
    pub fn answer_at(&self, y: i32, view_height: i32) -> Option<usize> {
        let (_, choices) = self.ask.as_ref()?;
        let _ = view_height;
        let line = (y - self.ask_top).div_euclid(self.ask_line.max(1));
        (line >= 0 && (line as usize) < choices.len()).then_some(line as usize)
    }

    /// How far the light of rooms is in now (0..1): towards 1 while the
    /// Avatar is in a house, towards 0 outside, most of the way within half
    /// a second of game time.
    fn room_light(&mut self, in_house: bool) -> f32 {
        let (was, at) = self.view.room_light;
        let dt = self.tick.wrapping_sub(at) as f32;
        let target = if in_house { 1.0 } else { 0.0 };
        let k = if dt > 90.0 { 1.0 } else { 1.0 - (-dt / 6.0).exp() };
        let now = was + (target - was) * k;
        self.view.room_light = (now, self.tick);
        now
    }

    /// The general light to draw with now: on the way from the one drawn
    /// last to `target`, most of the way within a second of game time (a
    /// jump of more than a few seconds, as after loading or sleeping, goes
    /// there at once).
    /// Whether the sun shines where the Avatar is (shadows, the light of
    /// the time of day), with some patience: in a big cave the void around
    /// it is not seen from every spot, and the light and the shadows came
    /// and went from step to step. Once in a cave it takes open ground
    /// (hardly any void around) to be under the sky again; once outside it
    /// takes as much void as a cave has.
    pub(crate) fn sky_here(&mut self, x: i32, y: i32) -> bool {
        let map_no = self.cur_map;
        let map = self.map();
        let was = self.view.sky_was.filter(|w| w.0 == map_no).map(|w| w.1);
        let sky = crate::shadows::outdoors(map_no) && !crate::shadows::sees_stars(map, x, y) && {
            let void = crate::shadows::void_directions(map, x, y);
            let open = if was == Some(false) { crate::shadows::VOID_ROOM - 1 } else { crate::shadows::VOID_ROOM };
            void < open
        };
        self.view.sky_was = Some((map_no, sky));
        sky
    }

    fn ambient_light(&mut self, target: [f32; 3]) -> [f32; 3] {
        let now = self.tick;
        let rgb = match self.view.ambient_now {
            Some((was, at)) => {
                // (30 ticks are a second)
                let dt = now.wrapping_sub(at) as f32;
                let k = if dt > 90.0 { 1.0 } else { 1.0 - (-dt / 12.0).exp() };
                [0, 1, 2].map(|c| was[c] + (target[c] - was[c]) * k)
            }
            None => target,
        };
        self.view.ambient_now = Some((rgb, now));
        rgb
    }

    /// The point the view is centred on in this frame.  With the smooth
    /// camera option it glides after the camera target instead of
    /// jumping with every animation step.
    fn view_centre(&mut self) -> (i32, i32, i32) {
        let target = self.camera_position();
        // an earthquake shakes the view directly; it is not smoothed away
        let (qx, qy) = self.screen.quake_offset;
        let quake = (2 * qx + 4 * qy, -2 * qx + 4 * qy);
        let t = ((target.0 - quake.0) as f32, (target.1 - quake.1) as f32, target.2 as f32);
        let now = std::time::Instant::now();
        let far = |c: (f32, f32, f32)| (c.0 - t.0).abs().max((c.1 - t.1).abs()) > 1500.0;
        self.view.cam_exact = None;
        if let Some(c) = self.camera_ride(t, now) {
            let c = (c.0 + quake.0 as f32, c.1 + quake.1 as f32, c.2);
            self.view.cam_exact = Some(c);
            return (c.0.round() as i32, c.1.round() as i32, c.2.round() as i32);
        }
        // Climbing, the figure rises by less than a pixel a picture (24 in
        // half a second), and a view following it in whole pixels stood
        // still every fifth picture or so: all the world stuttered. While
        // the one followed climbs or jumps, the camera keeps to where he is
        // drawn, unrounded, and the world is shifted by the rest of a pixel
        // (fine scrolling); the gliding camera goes on from there afterwards.
        if !self.options.smooth_camera || self.ui.menu.is_some() || self.stasis {
            self.view.cam_jump = None;
        } else if let Some(c) = self.camera_on_figure(t, now) {
            let c = (c.0 + quake.0 as f32, c.1 + quake.1 as f32, c.2);
            self.view.cam_exact = Some(c);
            return (c.0.round() as i32, c.1.round() as i32, c.2.round() as i32);
        }
        match self.view.cam_smooth {
            // The camera is pulled after its target like on a damped spring.
            // A walking figure covers a different distance with every step
            // of its animation; a camera fixed to it would scroll the whole
            // landscape at that uneven pace, which makes fences and paving
            // shimmer.  This way the ground moves evenly and the figure
            // sways a little instead, as its feet do.
            // In a scene that moves the Avatar (in stasis) the view stays on
            // him: scripts walk him a step and let him wait for the others,
            // and a camera still closing up during the wait slid him across
            // the screen in the pose of a step (the march to the execution).
            Some((c, last)) if self.options.smooth_camera && self.ui.menu.is_none() && !far(c) && !self.scene_follows_avatar() => {
                self.view.cam_scene = false;
                self.view.cam_settle = None;
                // Once the target stands still the camera closes up quickly:
                // a view creeping on pixel by pixel shimmers as well.
                let since = match self.view.cam_target {
                    Some((p, since)) if p == t => since,
                    _ => now,
                };
                self.view.cam_target = Some((t, since));
                let resting = now.duration_since(since).as_secs_f32() > 0.05;
                // A figure that glides at an even pace (option "even
                // walking") needs no long spring to even its steps out: the
                // camera keeps close to it. With the long one it fell some
                // 17 pixels behind when he set out and closed up again when
                // he stopped, a jolt at either end of every walk.
                let even = matches!(self.camera, crate::effects::CameraMode::Follow(id) if matches!(self.view.lerps.get(&id), Some(Lerp::Glide(_))));
                let smooth_time = if resting { 0.06 } else if even { 0.08 } else { 0.2 };
                let dt = now.duration_since(last).as_secs_f32().min(0.1);
                let glide = |c: f32, t: f32, v: &mut f32| spring(c, t, v, smooth_time, dt);
                let mut v = self.view.cam_vel;
                let mut c = (glide(c.0, t.0, &mut v.0), glide(c.1, t.1, &mut v.1), glide(c.2, t.2, &mut v.2));
                let gap = (c.0 - t.0).abs().max((c.1 - t.1).abs()).max((c.2 - t.2).abs());
                // (four world units are one pixel of the view)
                if gap < 1.0 || (resting && gap < 6.0) {
                    // arrived
                    (c, v) = (t, (0.0, 0.0, 0.0));
                }
                self.view.cam_vel = v;
                self.view.cam_smooth = Some((c, now));
                let (sx, sy, sz) = pixel_steady(c, (target.0 - quake.0, target.1 - quake.1, target.2), &mut self.view.cam_pixels);
                (sx + quake.0, sy + quake.1, sz)
            }
            _ => {
                // A scene takes the Avatar over (the march to the execution):
                // the view, a few pixels behind him on its spring, jumped
                // onto him. It makes the distance up in a moment instead
                // (finer than whole pixels), then stays on him.
                let scene = self.options.smooth_camera && self.ui.menu.is_none() && self.scene_follows_avatar();
                let settle = if scene && !self.view.cam_scene {
                    self.view.cam_smooth.filter(|&(c, _)| !far(c)).map(|(c, last)| {
                        // (where the gliding camera would show the world
                        // now, in whole pixels kept from him, see
                        // `pixel_steady`: one more step of its spring)
                        let dt = now.duration_since(last).as_secs_f32().min(0.1);
                        let mut v = self.view.cam_vel;
                        let c = (spring(c.0, t.0, &mut v.0, 0.08, dt), spring(c.1, t.1, &mut v.1, 0.08, dt), spring(c.2, t.2, &mut v.2, 0.08, dt));
                        let ti = (t.0 as i32, t.1 as i32, t.2 as i32);
                        let r = pixel_steady(c, ti, &mut self.view.cam_pixels.clone());
                        let r = (r.0 as f32, r.1 as f32, r.2 as f32);
                        let w = to_whole_pixels(r);
                        ((r.0 + w.0 - t.0, r.1 + w.1 - t.1, r.2 + w.2 - t.2), now)
                    })
                } else if scene {
                    self.view.cam_settle
                } else {
                    None
                };
                self.view.cam_scene = scene;
                self.view.cam_vel = (0.0, 0.0, 0.0);
                self.view.cam_smooth = Some((t, now));
                self.view.cam_pixels = (0, 0);
                const SETTLE: f32 = 0.25;
                let k = settle.map_or(1.0, |(_, start)| now.duration_since(start).as_secs_f32() / SETTLE);
                self.view.cam_settle = settle.filter(|_| k < 1.0);
                let Some((off, _)) = self.view.cam_settle else { return target };
                let e = k * k * (3.0 - 2.0 * k);
                // (and over to the whole pixels of the view on him)
                let w = to_whole_pixels(t);
                let c = (t.0 + off.0 * (1.0 - e) + w.0 * e + quake.0 as f32, t.1 + off.1 * (1.0 - e) + w.1 * e + quake.1 as f32, t.2 + off.2 * (1.0 - e) + w.2 * e);
                self.view.cam_exact = Some(c);
                (c.0.round() as i32, c.1.round() as i32, c.2.round() as i32)
            }
        }
    }

    /// A script's camera ride (`Camera::scrollTo`, as when a conversation
    /// begins and the view goes over to the one spoken to): the game moves
    /// the view there in even steps, one a tick, and the gliding camera,
    /// pulled after them on its spring, set off slowly, sped up and stopped
    /// short at the end; it jerked. Instead the view rides there smoothly
    /// from where it was, setting off and coming to rest gently, worked out
    /// for each picture, in the time the game gives the ride. Where the
    /// view is in this picture; None: no ride (or it is over, or the view
    /// is wanted elsewhere now).
    fn camera_ride(&mut self, t: (f32, f32, f32), now: std::time::Instant) -> Option<(f32, f32, f32)> {
        if !self.options.smooth_camera || self.ui.menu.is_some() {
            self.view.cam_ride = None;
            return None;
        }
        if let crate::effects::CameraMode::Scroll(_, to, _, total) = self.camera {
            if self.view.cam_ride.is_none_or(|r| r.to != to) {
                let from = self.view.cam_smooth.map_or(t, |c| c.0);
                self.view.cam_ride = Some(CamRide { from, to, start: now, seconds: total as f32 / 30.0 });
            }
        }
        let r = self.view.cam_ride?;
        // over when it is there, or when the view is wanted somewhere else
        // than where it goes (a fixed point or a figure there go on from it)
        let k = now.duration_since(r.start).as_secs_f32() / r.seconds.max(0.01);
        let scrolling = matches!(self.camera, crate::effects::CameraMode::Scroll(..));
        let away = (t.0 - r.to.0 as f32).abs().max((t.1 - r.to.1 as f32).abs()) > 8.0;
        if k >= 1.0 || (!scrolling && away) {
            self.view.cam_ride = None;
            return None;
        }
        let e = k * k * (3.0 - 2.0 * k);
        let to = (r.to.0 as f32, r.to.1 as f32, r.to.2 as f32);
        let c = (r.from.0 + (to.0 - r.from.0) * e, r.from.1 + (to.1 - r.from.1) * e, r.from.2 + (to.2 - r.from.2) * e);
        // (the gliding camera goes on from here when the ride is over)
        self.view.cam_smooth = Some((c, now));
        self.view.cam_vel = (0.0, 0.0, 0.0);
        self.view.cam_pixels = (0, 0);
        Some(c)
    }

    /// Where the view is (unrounded) while the one the camera follows
    /// climbs onto a ledge, jumps or falls, and a little after; None: the
    /// gliding camera as ever. Sets where the gliding camera is and how fast
    /// it goes, to go on from there.
    ///
    /// Climbing, the camera is where he is drawn: he rises by less than a
    /// pixel a picture, and a view following in whole pixels stood still
    /// every fifth picture or so. Jumping or falling, it glides after him
    /// as when walking (a running jump hangs in the air for a moment and
    /// then shoots on), but finer, and not up his arc: the view rose and
    /// fell with every jump, in whole pixels and twice changing its way. It
    /// keeps the height it had when he set off and only goes down when he
    /// comes down below that (a jump or a fall down). Afterwards it goes
    /// over to the gliding camera gently: to his new height, to where that
    /// aims and as tightly as that follows (handed over at once, the walking
    /// camera, kept close to him, rushed after him from far behind; and on
    /// landing snapped the last few pixels). The gliding camera shows the
    /// world in whole pixels, this one finer (fine scrolling): the part of a
    /// pixel between the two is made up gently at either end, and so is a
    /// start where the view was elsewhere (climbing, where the gliding
    /// camera was behind him), else the world jumped by it. `t`: the gliding
    /// camera's target.
    fn camera_on_figure(&mut self, t: (f32, f32, f32), now: std::time::Instant) -> Option<(f32, f32, f32)> {
        use crate::anim::{AIRWALK_JUMP, CLIMB_FIRST, CLIMB_LAST, JUMP, JUMP_UP, RUNNING_JUMP};
        /// (seconds: making up for where the view was at the start; going
        /// over to the gliding camera; the springs across and up)
        const START: f32 = 0.25;
        const AFTER: f32 = 0.4;
        const SPRING: f32 = 0.2;
        const SPRING_UP: f32 = 0.12;
        let crate::effects::CameraMode::Follow(id) = self.camera else {
            self.view.cam_jump = None;
            return None;
        };
        let (anim, busy, falling) = self.actors.get(&id).map_or((0, false, false), |m| (m.last_anim(), m.busy(), m.falling()));
        let climbing = busy && (CLIMB_FIRST..=CLIMB_LAST).contains(&anim) && self.view.lerps.contains_key(&id);
        let jumping = !climbing && busy && (matches!(anim, JUMP | AIRWALK_JUMP | RUNNING_JUMP | JUMP_UP) || falling);
        let doing = if climbing { Some(Doing::Climb) } else if jumping { Some(Doing::Jump) } else { None };
        if doing.is_none() && self.view.cam_jump.is_none() {
            return None;
        }
        let p = self.drawn_position(id)?;
        let z = p.2 + 20.0;
        let (cam, last) = self.view.cam_smooth.unwrap_or(((p.0, p.1, z), now));
        // (carried off somewhere else - a teleporter he jumped into: there at once)
        if (cam.0 - p.0).abs().max((cam.1 - p.1).abs()) > 1500.0 {
            self.view.cam_jump = None;
            return None;
        }
        let ease = |k: f32| {
            let k = k.clamp(0.0, 1.0);
            k * k * (3.0 - 2.0 * k)
        };
        let shift = |c: (f32, f32, f32), d: (f32, f32, f32), k: f32| (c.0 + d.0 * k, c.1 + d.1 * k, c.2 + d.2 * k);
        let dt = now.duration_since(last).as_secs_f32().min(0.1);
        let mut v = self.view.cam_vel;
        // something new begins (or after the gliding camera): from where
        // the view is, and the height it has
        let (mut j, fresh) = match self.view.cam_jump {
            Some(j) if doing.is_none() || doing == Some(j.doing) => (j, false),
            was => {
                // (after the gliding camera: where it showed the world, in
                // whole pixels kept from him, see `pixel_steady`)
                let gliding = || {
                    let ti = (t.0.round() as i32, t.1.round() as i32, t.2.round() as i32);
                    let r = pixel_steady(cam, ti, &mut self.view.cam_pixels.clone());
                    let r = (r.0 as f32, r.1 as f32, r.2 as f32);
                    shift(r, to_whole_pixels(r), 1.0)
                };
                let shown = was.map_or_else(gliding, |j| j.shown);
                (CamJump { doing: doing.unwrap_or(Doing::Jump), held: cam.2, start: (0.0, 0.0, 0.0), shown, since: now, after: None }, true)
            }
        };
        if doing.is_none() && j.after.is_none() {
            j.after = Some((now, t));
        }
        if doing.is_some() {
            j.after = None;
        }
        // afterwards: how far over to the gliding camera
        let k = j.after.map(|(start, _)| now.duration_since(start).as_secs_f32() / AFTER);
        let e = k.map_or(0.0, ease);
        let c = if doing == Some(Doing::Climb) {
            let c = (p.0, p.1, z);
            if dt > 0.0 {
                v = ((c.0 - cam.0) / dt, (c.1 - cam.1) / dt, (c.2 - cam.2) / dt);
            }
            c
        } else {
            // (the gliding camera's spring: closer to one walking evenly)
            let even = matches!(self.view.lerps.get(&id), Some(Lerp::Glide(_)));
            let tight = SPRING + (if even { 0.08 } else { SPRING } - SPRING) * e;
            let aim = (p.0 + (t.0 - p.0) * e, p.1 + (t.1 - p.1) * e, if doing.is_some() { j.held.min(z) } else { z });
            (spring(cam.0, aim.0, &mut v.0, tight, dt), spring(cam.1, aim.1, &mut v.1, tight, dt), spring(cam.2, aim.2, &mut v.2, SPRING_UP, dt))
        };
        if fresh {
            j.start = (j.shown.0 - c.0, j.shown.1 - c.1, j.shown.2 - c.2);
        }
        // (he has walked on since)
        let walked_on = j.after.is_some_and(|(_, was)| (was.0, was.1) != (t.0, t.1));
        if let Some(k) = k {
            // over to the gliding camera when that shows the world as this
            // one does: when it has come to where he stands (closer than it
            // would snap to it), or he has walked on (then it follows him
            // as this one)
            let there = (c.0 - t.0).abs().max((c.1 - t.1).abs()).max((c.2 - t.2).abs()) < 0.3;
            if k >= 1.0 && (there || walked_on) {
                self.view.cam_jump = None;
                return None;
            }
        }
        self.view.cam_smooth = Some((c, now));
        self.view.cam_vel = v;
        // made up: where the view was at the start
        let shown = shift(c, j.start, 1.0 - ease(now.duration_since(j.since).as_secs_f32() / START));
        // and over to the whole pixels of the gliding camera at the end:
        // standing, those where he stands (the camera comes to rest there);
        // walking on, those it keeps from him on the way (see
        // `pixel_steady`; and goes on with the same)
        let ti = (t.0.round() as i32, t.1.round() as i32, t.2.round() as i32);
        let r = pixel_steady(c, ti, &mut self.view.cam_pixels);
        let whole = if walked_on {
            let r = (r.0 as f32, r.1 as f32, r.2 as f32);
            shift(r, to_whole_pixels(r), 1.0)
        } else {
            shift(c, to_whole_pixels(t), 1.0)
        };
        j.shown = shift(shown, (whole.0 - shown.0, whole.1 - shown.1, whole.2 - shown.2), e);
        self.view.cam_jump = Some(j);
        Some(j.shown)
    }

    /// The view follows the Avatar while a scene moves him (stasis).
    fn scene_follows_avatar(&self) -> bool {
        self.stasis && matches!(self.camera, crate::effects::CameraMode::Follow(AVATAR))
    }

    /// Is the gliding camera still on its way? Then frames have to be
    /// drawn even though the game state did not change.
    pub fn camera_gliding(&self) -> bool {
        let t = self.camera_position();
        self.options.smooth_camera
            && (!self.view.lerps.is_empty()
                || self.view.cam_ride.is_some()
                || self.view.cam_jump.is_some()
                || self.view.cam_settle.is_some()
                || self.view.cam_smooth.is_some_and(|(c, _)| (c.0 - t.0 as f32).abs() + (c.1 - t.1 as f32).abs() + (c.2 - t.2 as f32).abs() >= 1.0)
                || self.view.cam_vel != (0.0, 0.0, 0.0))
    }

    /// Where an actor is drawn at this moment in the world, unrounded (with
    /// the smooth movement option between its steps; else where it is).
    pub(crate) fn drawn_position(&mut self, id: u16) -> Option<(f32, f32, f32)> {
        if let Some(l) = self.view.lerps.get_mut(&id) {
            return Some(l.exact(std::time::Instant::now()));
        }
        self.map().get(id).map(|it| (it.x as f32, it.y as f32, it.z as f32))
    }

    /// Where an item was drawn in the last frame (view coordinates).
    pub fn shown_at(&self, id: u16) -> Option<(i32, i32)> {
        let idx = self.map().index(id)?;
        self.view.painted.iter().find(|p| p.index == idx).map(|p| (p.sx, p.sy))
    }

    /// Is the backpack on the Avatar's back drawn at a view position? It is
    /// part of his pictures, so it is told by its brown colours, looked up
    /// in the original pictures (with "show armour" a leather tunic is
    /// brown as well). A few brown pixels of the belt do not count: around
    /// the point there has to be more of the pack.
    pub fn backpack_at(&mut self, x: i32, y: i32) -> bool {
        const PACK: std::ops::RangeInclusive<u16> = 213..=223;
        if self.view_turned() || self.pick_world(x, y, 0) != Some(AVATAR) {
            return false;
        }
        let Some(av) = self.map().index(AVATAR) else { return false };
        let Some(p) = self.view.painted.iter().rev().find(|p| p.index == av) else { return false };
        let Some(shape) = self.data.shapes.original(crate::outfit::AVATAR_SHAPE) else { return false };
        let Some(f) = shape.frames.get(p.frame as usize) else { return false };
        let col = if p.flipped { p.sx + f.xoff - 1 - x } else { x - (p.sx - f.xoff) };
        let row = self.unflip_y(y) - (p.sy - f.yoff);
        let brown = |c: i32, r: i32| {
            c >= 0 && r >= 0 && c < f.width && r < f.height && PACK.contains(&{ f.pixels[(r * f.width + c) as usize] })
        };
        if !brown(col, row) {
            return false;
        }
        let around = (-2..=2).flat_map(|dr| (-2..=2).map(move |dc| (dc, dr))).filter(|&(dc, dr)| brown(col + dc, row + dr)).count();
        around >= 10
    }

    /// A row of the view as the world was drawn: with the view upside
    /// down (a lever in the game turns it), what is shown at row `y` was
    /// drawn at the mirrored row. Clicks on the world go through this, so
    /// that they hit what is seen there; walking by keys or towards the
    /// pointer stays turned round, as in the original.
    pub fn unflip_y(&self, y: i32) -> i32 {
        if self.screen.inverted { self.view.size.1 - 1 - y } else { y }
    }

    /// The object id of the topmost item drawn at a screen position.
    pub fn pick(&mut self, x: i32, y: i32) -> Option<u16> {
        // open containers lie on top of the world
        if let Some((_, hit)) = self.pick_gump(x, y) {
            return hit;
        }
        let top = self.pick_world(x, y, 0);
        // (a key hidden behind it right there, option "hidden keys")
        self.pick_hidden(x, y, top)
    }

    /// The topmost item of the world view at a position, ignoring `skip`.
    pub fn pick_world(&mut self, x: i32, y: i32, skip: u16) -> Option<u16> {
        let y = self.unflip_y(y);
        if self.view_turned() {
            // the turned picture keeps what is drawn at every pixel
            let skip_index = if skip != 0 { self.map().index(skip) } else { None };
            let index = self.turn.pick(x, y, skip_index)?;
            let id = self.map().items.get(index)?.id;
            return (id != 0 && id != skip).then_some(id);
        }
        for p in self.view.painted.iter().rev() {
            let Some(shape) = self.data.shapes.get(p.shape) else { continue };
            let Some(f) = shape.frames.get(p.frame as usize) else { continue };
            let col = if p.flipped { p.sx + f.xoff - 1 - x } else { x - (p.sx - f.xoff) };
            let row = y - (p.sy - f.yoff);
            if col < 0 || row < 0 || col >= f.width || row >= f.height {
                continue;
            }
            if f.pixels[(row * f.width + col) as usize] != shape::TRANSPARENT {
                let Some(id) = self.map().items.get(p.index).map(|it| it.id) else { continue };
                if id != 0 && id != skip {
                    // (option: a revealed tile of the invisible path over the lava)
                    return Some(self.revealed_tile_at(x, y, id).unwrap_or(id));
                }
            }
        }
        None
    }

    /// Is there a floor or roof between something not solid (`low`) and
    /// what stands higher in it (`high`, item `skip`)? A tall fire in a
    /// house reaches through the roof, but one on the roof does not burn.
    /// (Only a floor more than a step above the foot of `low` counts.)
    pub fn floor_between(&self, low: &WorldBox, high: &WorldBox, skip: u16) -> bool {
        if high.z <= low.z + 24 {
            return false;
        }
        self.map().items_near(high.x, high.y, 640).into_iter().any(|i| {
            let other = &self.map().items[i];
            let Some(oi) = self.data.infos.get(other.shape as usize) else { return false };
            if other.id == skip || !(oi.solid || oi.roof) {
                return false;
            }
            let ob = WorldBox::of(other, oi);
            ob.z > low.z + 24 && ob.z <= high.z && high.overlaps_xy(&ob)
        })
    }

    /// An actor has moved: everything it newly stands on or runs into is
    /// told so ("got hit" script). This is how water drowns, lava burns
    /// and pressure plates notice someone. `force`: how hard the step was
    /// (see `effects::hit_force`), 0 for something put down.
    pub fn touch_items(&mut self, actor: u16, force: u16) {
        const EVENT_GOT_HIT: u32 = 6;
        const EVENT_HIT: u32 = 5;
        const EVENT_RELEASE: u32 = 9;
        const EVENT_JUST_MOVED: u32 = 0x12;
        let Some(it) = self.map().get(actor).copied().filter(|it| it.in_world()) else {
            // taken out of the world (picked up): what it lay on is let go
            for id in self.touching.remove(&actor).unwrap_or_default() {
                self.call_event(id, EVENT_RELEASE, &[]);
            }
            return;
        };
        let Some(info) = self.data.infos.get(it.shape as usize).copied() else { return };
        let b = WorldBox::of(&it, &info);
        // (a mover that cares what it hits is told of everything, also of
        // things without a script of their own: markers it turns at)
        let mover_hits = !it.is_actor() && self.scripts.usecode.event(it.shape, EVENT_HIT).is_some();
        let mut now = Vec::new();
        for i in self.map().items_near(it.x, it.y, 640) {
            let other = &self.map().items[i];
            if other.id == actor || other.id == 0 {
                continue;
            }
            if !mover_hits && self.scripts.usecode.event(other.shape, EVENT_GOT_HIT).is_none() && self.scripts.usecode.event(other.shape, EVENT_RELEASE).is_none() {
                continue;
            }
            let Some(oi) = self.data.infos.get(other.shape as usize) else { continue };
            let ob = WorldBox::of(other, oi);
            // standing on it, or inside it (one stands only on what is solid
            // or flat: the Avatar on a roof touched the top of a tall fire
            // in the house below and burnt)
            let on_top = ob.z + ob.zd == b.z && (oi.solid || ob.zd == 0);
            if !oi.solid && !on_top && self.floor_between(&ob, &b, actor) {
                continue;
            }
            if b.overlaps_xy(&ob) && (on_top || b.overlaps(&ob)) {
                now.push((other.id, on_top));
            } else if mover_hits && b.x >= ob.x - ob.xd && b.x - b.xd <= ob.x && b.y >= ob.y - ob.yd && b.y - b.yd <= ob.y
                && b.z < ob.z + ob.zd && b.z + b.zd > ob.z
            {
                // (for such a mover, brushing its side counts too)
                now.push((other.id, false));
            }
        }
        let ids: Vec<u16> = now.iter().map(|n| n.0).collect();
        let before = self.touching.insert(actor, ids.clone()).unwrap_or_default();
        // stepped off: pressure plates spring back, sinking floors stop
        let mut released = false;
        for id in before.iter().filter(|id| !ids.contains(id)) {
            released = true;
            self.call_event(*id, EVENT_RELEASE, &[]);
        }
        if released {
            self.call_event(actor, EVENT_RELEASE, &[]);
        }
        if actor == AVATAR {
            // (the Avatar's own script, for spells that follow him)
            self.call_event(actor, EVENT_JUST_MOVED, &[]);
        }
        for (id, floor) in now {
            // The ground underfoot is told with every step (its script
            // keeps itself from running twice); other things only when
            // the contact is new.
            if floor || !before.contains(&id) {
                // arguments: who touched, and with how much force
                let mut args = actor.to_le_bytes().to_vec();
                args.extend_from_slice(&force.to_le_bytes());
                self.call_event(id, EVENT_GOT_HIT, &args);
                if !floor {
                    self.call_event(actor, EVENT_HIT, &[id.to_le_bytes(), force.to_le_bytes()].concat());
                }
            }
        }
    }

    /// The player looks at (single click) or uses (double click) an item.
    pub fn interact(&mut self, id: u16, use_it: bool) {
        if self.stasis || self.ask.is_some() || self.ui.reader.is_some() || self.ui.slider.is_some() {
            return;
        }
        // searching a body: its belongings show in the window for the dead
        if use_it && id != AVATAR && self.fights.states.get(&id).is_some_and(|s| s.dead) {
            const BODY_GUMP: u32 = 12;
            if self.ui.gumps.iter().any(|g| g.owner == id) {
                self.close_gump(id);
            } else {
                self.open_gump(id, BODY_GUMP);
            }
            return;
        }
        // drinking from a stack of potions: one comes off it and is drunk
        let id = if use_it { self.one_potion_off(id) } else { id };
        // a bed (or the bedroll) is already asking or sleeping: a second one
        // started meanwhile (the other half of the same bed) would leave
        // the Avatar frozen for good
        if use_it && self.bed_busy(id) {
            return;
        }
        if !use_it && self.look_at_puzzle_spot(id) {
            return;
        }
        // armour or a weapon in his backpack: "use" puts it on
        if use_it && self.root_container(id) == AVATAR && self.wears_on_use(id) {
            self.wear(id);
            return;
        }
        // (option: the guards at the palace door stop it)
        if use_it && self.guards_keep_door(id) {
            return;
        }
        self.call_event(id, if use_it { 1 } else { 0 }, &[]);
    }

    /// Runs the "cachein" scripts of the current map's items. The game
    /// does this when a map is entered; it starts the map's music.
    pub fn cache_in(&mut self) {
        const EVENT_CACHEIN: u32 = 4;
        let ids: Vec<u16> = self
            .map()
            .items
            .iter()
            .filter(|it| it.in_world() && it.id >= 256 && self.scripts.usecode.event(it.shape, EVENT_CACHEIN).is_some())
            .map(|it| it.id)
            .collect();
        for id in ids {
            self.call_event(id, EVENT_CACHEIN, &[]);
        }
    }

    /// The sound of a foot coming down depends on the ground: stone,
    /// water and wooden planks have their own, everything else the default.
    fn play_footstep(&mut self, actor: &Item, running: bool) {
        let Some(si) = self.data.infos.get(actor.shape as usize) else { return };
        let b = WorldBox::of(actor, si);
        let info = self.map().position_info(&b, &b, &self.data.infos, actor.id);
        let (true, Some(floor)) = (info.supported, info.land_shape) else { return };
        let sfx = match floor {
            0x03 | 0x04 | 0x09 | 0x0B | 0x5C | 0x5E => 0x2B,
            0x7E | 0x80 => 0xCD,
            0xA1..=0xA4 => if running { 0x99 } else { 0x91 },
            _ => if running { 0x97 } else { 0x90 },
        };
        // every step sounds a little different
        let pitch = 1.0 + ((self.rng.next() % 0x2000) as f32 - 4096.0) / 65536.0;
        let volume = self.sfx_volume(actor.id);
        self.audio.play_sfx_pitched(sfx, actor.id, volume, pitch);
    }

    /// The sound options take effect, and with spatial sound the effects
    /// of objects follow where they are: from the left or right of the
    /// view, quieter the farther they are from the Avatar.
    pub fn place_sounds(&mut self) {
        self.audio.set_soundfont(self.options.better_music);
        self.audio.set_album(self.options.album_music);
        self.audio.set_better(self.options.better_sound);
        self.audio.set_spatial(self.options.spatial_sound);
        if !self.audio.spatial() {
            return;
        }
        let half = (self.view.size.0 / 2).max(1) as f32;
        let spots: Vec<(u16, f32, f32)> = self
            .audio
            .sound_objects()
            .into_iter()
            .filter_map(|o| {
                if o == AVATAR {
                    // the view is centred on him; also while the camera catches up
                    return Some((o, 0.0, 1.0));
                }
                let it = self.map().get(o).copied().filter(|it| it.in_world())?;
                let (sx, _) = self.to_screen(it.x, it.y, it.z);
                // never quite all on one side
                let pan = ((sx as f32 - half) / half).clamp(-1.0, 1.0) * 0.75;
                Some((o, pan, self.sfx_volume(o)))
            })
            .collect();
        self.audio.place_sounds(&spots);
    }

    /// How loud a sound made by an object is for the player (0.0..=1.0).
    pub fn sfx_volume(&self, object: u16) -> f32 {
        let Some(it) = self.map().get(object).filter(|it| it.in_world() && object != 0) else { return 1.0 };
        let av = self.avatar();
        let dist = (it.x - av.x).abs().max((it.y - av.y).abs()) as f32;
        (1.0 - dist / 1600.0).clamp(0.0, 1.0)
    }

    /// Shows a short message at the top of the view for a few seconds.
    pub fn notify(&mut self, text: &str) {
        self.ui.notice = Some((text.to_string(), std::time::Instant::now()));
    }

    fn draw_notice(&mut self, surf: &mut Surface) {
        let Some((text, since)) = &self.ui.notice else { return };
        if since.elapsed().as_secs_f32() > 3.0 {
            self.ui.notice = None;
            return;
        }
        let ts = self.text_scale();
        if let Some(font) = &self.data.font {
            font.draw_centered_at(surf, text, surf.width / 2, 12 + font.height_at(ts), surf.width - 40, &self.data.pal, ts);
        }
    }

    /// Saves the game and tells the player how it went.
    pub fn quick_save(&mut self) {
        let msg = match (self.save_game(), self.language) {
            (Ok(_), 'G') => "Spiel gespeichert.".to_string(),
            (Ok(_), 'F') => "Partie sauvegard\u{82}e.".to_string(),
            (Ok(_), _) => "Game saved.".to_string(),
            (Err(e), _) => {
                eprintln!("save: {e}");
                e
            }
        };
        self.notify(&msg);
    }

    /// Loads the saved game and tells the player how it went.
    pub fn quick_load(&mut self) {
        let msg = match (self.load_game(), self.language) {
            (Ok(()), 'G') => "Spiel geladen.".to_string(),
            (Ok(()), 'F') => "Partie charg\u{82}e.".to_string(),
            (Ok(()), _) => "Game loaded.".to_string(),
            (Err(e), _) => {
                eprintln!("load: {e}");
                e
            }
        };
        self.notify(&msg);
    }

    /// One-line description of an item for debugging.
    pub fn describe(&self, it: &Item) -> String {
        let family = self.data.infos.get(it.shape as usize).map_or(0, |si| si.family);
let si = self.data.infos.get(it.shape as usize).copied().unwrap_or_default();
        let kind: String = [(si.solid, 's'), (si.land, 'l'), (si.sea, 'w'), (si.damaging, 'd'), (si.roof, 'r'), (si.fixed, 'f')]
            .iter()
            .filter(|k| k.0)
            .map(|k| k.1)
            .collect();
        format!("id {:5} shape {:4} frame {:3} at {},{},{} flags {:04X} q {} npc {} map {} parent {} family {} [{}] pad {}x{}x{}",
                it.id, it.shape, it.frame, it.x, it.y, it.z, it.flags, it.quality, it.npc, it.mapnum, it.parent, family, kind, si.x, si.y, si.z)
    }
}

/// Height from which on everything is hidden because the Avatar stands
/// below a roof. Only the middle half of his footprint counts, as in the
/// original: with the whole of it, an eave he merely brushed while walking
/// past a house hid the upper floor for a moment.
pub fn roof_above(map: &MapData, infos: &[crate::shape::ShapeInfo], avatar: &Item) -> Option<i32> {
    let (xd, yd) = infos.get(avatar.shape as usize).map_or((64, 64), |si| { let b = WorldBox::of(avatar, si); (b.xd, b.yd) });
    let probe = WorldBox { x: avatar.x - xd / 4, y: avatar.y - yd / 4, z: avatar.z, xd: xd / 2, yd: yd / 2, zd: 16 };
    map.position_info(&probe, &probe, infos, AVATAR).roof_z
}

/// The gliding camera `c` (unrounded) as a point that keeps its distance
/// to the target `t` (the figure it follows) in whole pixels of the view:
/// across the screen ((x - y) / 4) and down it ((x + y) / 8) the distance
/// is rounded, not the camera's own place. Rounded on their own, figure
/// and camera each moved 1 or 2 pixels a picture by turns, out of step, and
/// the figure shook a pixel to and fro on the screen; now both move alike
/// and it shifts only as the distance itself grows or shrinks by a pixel.
///
/// `pixels`: the distance (across, down) used for the last picture. It is
/// kept until the real one is clearly another: walking on, the distance
/// stays about the same, and where that was near the middle between two
/// pixels (8.5) the slightest change tipped it to and fro - the figure
/// bobbed a pixel every few pictures, in some directions and not others.
fn pixel_steady(c: (f32, f32, f32), t: (i32, i32, i32), pixels: &mut (i32, i32)) -> (i32, i32, i32) {
    let (tx, ty, tz) = (t.0 as f32, t.1 as f32, t.2 as f32);
    // the distance in pixels across and down, whole
    let steady = |was: i32, now: f32| if (now - was as f32).abs() > 0.75 { now.round() as i32 } else { was };
    let across = steady(pixels.0, ((c.0 - c.1) - (tx - ty)) / 4.0);
    let down = steady(pixels.1, ((c.0 + c.1) - (tx + ty)) / 8.0);
    *pixels = (across, down);
    // the camera's x - y and x + y: the target's, shifted by whole pixels
    // (the view rounds them down: shifted by 4 and 8, they stay whole
    // pixels apart from the target's)
    let a = (t.0 - t.1) + 4 * across;
    let b = (t.0 + t.1) + 8 * down;
    // (a + b is even: x and y come out whole)
    ((a + b) / 2, (b - a) / 2, (c.2 - tz).round() as i32 + t.2)
}

/// A camera ride of a script, as the view shows it (`Game::camera_ride`).
#[derive(Clone, Copy)]
pub(crate) struct CamRide {
    from: (f32, f32, f32),
    to: (i32, i32, i32),
    start: std::time::Instant,
    seconds: f32,
}

/// The camera over a climb or a jump, as the view shows it
/// (`Game::camera_on_figure`): over which; the height it keeps; how far
/// the view was off at the start (made up gently), and since when; where
/// it was shown last; and once that is over: since when it goes over to
/// the gliding camera, and that one's target then.
#[derive(Clone, Copy)]
pub(crate) struct CamJump {
    doing: Doing,
    held: f32,
    start: (f32, f32, f32),
    since: std::time::Instant,
    shown: (f32, f32, f32),
    after: Option<(std::time::Instant, (f32, f32, f32))>,
}

#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Climb,
    Jump,
}

/// One picture's way of a camera `c` (one axis) pulled after its target `t`
/// like on a damped spring that comes to rest in about `smooth_time`
/// seconds, `dt` seconds after the last; `v`: how fast it goes.
fn spring(c: f32, t: f32, v: &mut f32, smooth_time: f32, dt: f32) -> f32 {
    let omega = 2.0 / smooth_time;
    let x = omega * dt;
    let decay = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
    let change = c - t;
    let temp = (*v + omega * change) * dt;
    *v = (*v - omega * temp) * decay;
    t + (change + temp) * decay
}

/// How far to move a camera at `c` (unrounded) so that with fine scrolling
/// it shows the world where the gliding camera at `c` does, in whole pixels
/// (as `Game::draw` works out `ViewState::fine`).
fn to_whole_pixels(c: (f32, f32, f32)) -> (f32, f32, f32) {
    let r = (c.0.round() as i32, c.1.round() as i32, c.2.round() as i32);
    let across = crate::sorter::figure_sx(r.0, r.1) as f32 - (c.0 - c.1) / 4.0;
    let down = crate::sorter::figure_sy(r.0, r.1, r.2) as f32 - ((c.0 + c.1) / 8.0 - c.2);
    // (2 units along x and back along y are half a pixel across; a unit up
    // is a pixel up)
    (2.0 * across, -2.0 * across, -down)
}

/// The top left of the view on the screen, around the camera point `cam`
/// in a picture of `size`.
fn view_origin(cam: (i32, i32, i32), size: (i32, i32)) -> (i32, i32) {
    // (as view::render places it)
    (crate::sorter::figure_sx(cam.0, cam.1) - size.0 / 2, crate::sorter::figure_sy(cam.0, cam.1, cam.2) - size.1 / 2)
}

#[cfg(test)]
mod tests {
    use super::Glide;
    use std::time::{Duration, Instant};

    /// The Avatar's walk: what each frame moves him (world units), from
    /// standing; a frame lasts two ticks.
    const WALK: [i32; 8] = [32, 24, 16, 32, 32, 16, 16, 32];
    const FRAME: Duration = Duration::from_nanos(2_000_000_000 / 30);
    const PICTURE: Duration = Duration::from_nanos(1_000_000_000 / 60);
    /// The pose he stands in; walking, frame n of the walk is pose n + 1.
    const STANDING: super::Pose = (0, false);

    /// A figure walking along x from 0 at the walk's even pace, as the game
    /// sets it up for the first step.
    fn setting_out(t: Instant) -> Glide {
        let speed = WALK.iter().sum::<i32>() as f32 / (WALK.len() as f32 * 2.0);
        // the head start, as the game works it out (`AnimAction::stride_slack`)
        let even = WALK.iter().sum::<i32>() as f32 / WALK.len() as f32;
        let mut slack: f32 = 0.0;
        for start in 0..WALK.len() {
            let mut short = 0.0;
            for k in 0..WALK.len() {
                short += even - WALK[(start + k) % WALK.len()] as f32;
                slack = slack.max(short);
            }
        }
        let margin = super::MARGIN * speed * 2.0;
        let hold_until = t + Duration::from_secs_f32((slack + margin) / (speed * 30.0));
        Glide { at: (0.0, 0.0, 0.0), way: [((0, 0, 0), STANDING), ((WALK[0], 0, 0), (1, false))].into_iter().collect(), speed, lag: speed * 2.0, due: t + FRAME, last: t, hold_until, closest: margin, closest_before: margin, stretch: t }
    }

    /// Walks `frames` frames, drawing at 60 pictures a second; returns
    /// where the figure was drawn in each picture and where the actor was.
    fn walk(frames: usize) -> (Vec<(f32, i32)>, Instant, Glide) {
        let t0 = Instant::now();
        let mut g = setting_out(t0);
        let mut real = WALK[0];
        let mut drawn = Vec::new();
        for k in 1..=frames {
            for p in 0..4 {
                g.advance(t0 + FRAME * (k as u32 - 1) + PICTURE * p);
                drawn.push((g.at.0, real));
            }
            if k < frames {
                real += WALK[k % WALK.len()];
                g.way.push_back(((real, 0, 0), (k as u32 % WALK.len() as u32 + 1, false)));
                g.due = t0 + FRAME * (k as u32 + 1);
            }
        }
        (drawn, t0 + FRAME * frames as u32, g)
    }

    #[test]
    fn never_ahead_of_the_actor() {
        let (drawn, ..) = walk(40);
        for (i, &(at, real)) in drawn.iter().enumerate() {
            assert!(at <= real as f32 + 0.01, "picture {i}: drawn at {at}, the actor is at {real}");
        }
        // and goes on: always forward, never back
        assert!(drawn.windows(2).all(|w| w[1].0 >= w[0].0));
    }

    #[test]
    fn walks_at_an_even_pace() {
        let (drawn, ..) = walk(40);
        // after setting out: per picture, how far it went
        let steps: Vec<f32> = drawn[16..].windows(2).map(|w| w[1].0 - w[0].0).collect();
        let mean = steps.iter().sum::<f32>() / steps.len() as f32;
        for (i, s) in steps.iter().enumerate() {
            assert!((s - mean).abs() < 0.05 * mean, "picture {}: moved {s}, on average {mean}\n{:?}\nbehind {:?}", i + 16, steps, drawn[16..].iter().map(|d| d.1 as f32 - d.0).collect::<Vec<_>>());
        }
        // (frame by frame the walk moves 16 to 32 units: twice as far)
    }

    #[test]
    fn closes_up_after_the_last_step() {
        let (drawn, end, mut g) = walk(20);
        let real = drawn.last().unwrap().1;
        // stopped: within about a frame and a half after the next step was due
        let mut t = end;
        while !g.way.is_empty() && t < end + FRAME * 3 {
            t += PICTURE / 4;
            g.advance(t);
        }
        assert!(g.way.is_empty(), "still behind by {}", g.behind());
        assert_eq!(g.at.0, real as f32);
        assert!(t <= end + FRAME * 2 + Duration::from_millis(30), "took {:?} after the last frame", t - end);
    }

    #[test]
    fn walks_the_last_bit_in_the_walking_pose() {
        let t0 = Instant::now();
        let lerp = super::Lerp::Glide(setting_out(t0));
        // waiting for the head start: still standing
        assert_eq!(lerp.pose(), Some(STANDING));
        // stopped after 20 frames: in the pose of the last frame as long as
        // the figure is on its way, then the actor's own
        let (_, end, g) = walk(20);
        let mut lerp = super::Lerp::Glide(g);
        let last = (19 % WALK.len() as u32 + 1, false);
        let mut t = end;
        loop {
            t += PICTURE / 4;
            let (_, done) = lerp.position(t);
            if done {
                break;
            }
            assert_eq!(lerp.pose(), Some(last));
        }
        assert_eq!(lerp.pose(), None);
    }

    #[test]
    fn camera_keeps_whole_pixels_to_the_figure() {
        use crate::sorter::{figure_sx, figure_sy};
        for t in [(1000, 500, 8), (500, 1000, 8), (14527, 5887, 48), (3, 5, 0)] {
            for (dx, dy, dz) in [(6.3, -2.1, 0.4), (-13.7, 9.2, -1.0), (0.4, 0.4, 0.0), (25.0, 25.0, 3.0), (-1.9, -30.2, 0.0)] {
                let c = (t.0 as f32 + dx, t.1 as f32 + dy, t.2 as f32 + dz);
                // (a distance from before that is far off: the real one counts)
                let cam = super::pixel_steady(c, t, &mut (1000, 1000));
                // the figure's place on the screen, less the view's: whole
                // pixels, the distance rounded
                let across = figure_sx(cam.0, cam.1) - figure_sx(t.0, t.1);
                let down = figure_sy(cam.0, cam.1, 0) - figure_sy(t.0, t.1, 0);
                assert_eq!(across, ((dx - dy) / 4.0).round() as i32, "across, target {t:?} distance {dx},{dy}");
                assert_eq!(down, ((dx + dy) / 8.0).round() as i32, "down, target {t:?} distance {dx},{dy}");
                assert_eq!(cam.2, t.2 + dz.round() as i32);
            }
        }
    }

    #[test]
    fn camera_distance_does_not_tip_to_and_fro() {
        // a distance swaying about the middle between two pixels (8.5 down)
        let t = (1000, 600, 8);
        let mut pixels = (0, 0);
        let mut seen = Vec::new();
        for i in 0..40 {
            let down = 8.5 + if i % 2 == 0 { 0.1 } else { -0.1 };
            let c = (t.0 as f32 + 4.0 * down, t.1 as f32 + 4.0 * down, t.2 as f32);
            super::pixel_steady(c, t, &mut pixels);
            seen.push(pixels.1);
        }
        // it settles on one of the two and stays
        assert!(seen[1..].iter().all(|&d| d == seen[1]), "{seen:?}");
        // a real change of more than a pixel is followed
        let c = (t.0 as f32 + 4.0 * 11.0, t.1 as f32 + 4.0 * 11.0, t.2 as f32);
        super::pixel_steady(c, t, &mut pixels);
        assert_eq!(pixels.1, 11);
    }

    #[test]
    fn follows_a_corner_along_the_way() {
        // round a corner: the figure goes over the corner, not across it
        let t = Instant::now();
        let mut g = setting_out(t);
        g.way = [(0, 0, 0), (40, 0, 0), (40, 40, 0)].into_iter().map(|p| (p, STANDING)).collect();
        let mut now = t;
        while !g.way.is_empty() {
            now += PICTURE / 2;
            g.advance(now);
            let (x, y) = (g.at.0, g.at.1);
            assert!(y < 0.01 || (x - 40.0).abs() < 0.01, "cut the corner at {x},{y}");
            assert!(now < t + Duration::from_secs(2));
        }
        assert_eq!((g.at.0, g.at.1), (40.0, 40.0));
    }

    /// The language of a game folder: by its name (ENGLISH, GERMAN ...),
    /// or, where the data lie in the game folder itself, by its usecode.
    #[test]
    fn language_of_folder() {
        let base = std::env::temp_dir().join(format!("pagan-lang-{}", std::process::id()));
        let folder = |name: &str, files: &[&str]| {
            let dir = base.join(name);
            std::fs::create_dir_all(dir.join("USECODE")).unwrap();
            for f in files {
                std::fs::write(dir.join("USECODE").join(f), b"").unwrap();
            }
            let lang = super::language_of(&dir, &dir.join("USECODE"));
            std::fs::remove_dir_all(&dir).unwrap();
            lang
        };
        // the GOG version: the folder says it (the German one has both files)
        assert_eq!(folder("GERMAN", &["EUSECODE.FLX", "GUSECODE.FLX"]), 'G');
        assert_eq!(folder("ENGLISH", &["EUSECODE.FLX"]), 'E');
        // other versions: the usecode says it, whatever the folder's name
        assert_eq!(folder("ULTIMA8", &["EUSECODE.FLX", "GUSECODE.FLX"]), 'G');
        assert_eq!(folder("Ultima 8", &["FUSECODE.FLX"]), 'F');
        assert_eq!(folder("EA Games", &["EUSECODE.FLX", "UNKCOFF.DAT"]), 'E');
        assert_eq!(folder("empty", &[]), 'E');
        let _ = std::fs::remove_dir(&base);
    }
}
