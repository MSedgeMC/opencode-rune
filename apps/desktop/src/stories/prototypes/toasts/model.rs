//! `Toasts/Directions`: the stack every direction shares. One machine holds the toasts, their
//! timers and how each one leaves; the views only place what it says, so a direction is a way of
//! drawing these states and never a second copy of them.

/// A card's width (`toast.css`: 320).
pub const W: f32 = 320.0;
/// Toasts that show; older ones wait hidden (Sonner's `visibleToasts`).
pub const VISIBLE: usize = 3;
/// Sonner's swipe: a release past this many points dismisses,
pub const SWIPE: f32 = 45.0;
/// or one faster than this many points a millisecond, averaged from the press.
pub const FLICK: f32 = 0.11;
/// Seconds a leaving toast stays mounted while it travels out.
const LEAVE: f64 = 0.7;
/// Seconds a pressed action's confirmation shows before it leaves.
const CONFIRMED: f64 = 1.5;

/// Which direction draws the stack: the story's variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// Today's `opencode_ui::toast`, for comparison: it runs the app's own stack.
    #[default]
    Current,
    Stack,
    Shelf,
    Island,
    Column,
}

impl Direction {
    pub fn of(variant: usize) -> Direction {
        match variant {
            1 => Direction::Stack,
            2 => Direction::Shelf,
            3 => Direction::Island,
            4 => Direction::Column,
            _ => Direction::Current,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Direction::Current => "Current",
            Direction::Stack => "Stack",
            Direction::Shelf => "Shelf",
            Direction::Island => "Island",
            Direction::Column => "Column",
        }
    }
}

/// What a toast says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spec {
    pub title: &'static str,
    pub desc: Option<&'static str>,
    /// A success's tick before the words.
    pub tick: bool,
    /// Its one button, and what the toast says once it's pressed.
    pub action: Option<(&'static str, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Timer {
    Forever,
    Running { due: f64, total: f64 },
    /// The stack is held (hovered or dragged): `left` seconds wait for it to let go.
    Paused { left: f64, total: f64 },
}

/// Whether a hand has the toast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hand {
    Free,
    /// Dragged `dx` points from where it was pressed at `since`; `speed` is the pointer's, in
    /// points a second, as of `at`.
    Dragging { dx: f32, since: f64, speed: f32, at: f64 },
}

/// What a showing toast says: its message, or its action's confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Message,
    Confirmed,
}

/// How a toast left, which decides the way it travels out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Exit {
    /// Its time ran out.
    Expired,
    /// Its close button, or its action.
    Dismissed,
    /// Thrown from `dx` points; it covers the rest in `secs`.
    Swiped { dx: f32, secs: f32 },
    /// A newer toast took the last place that shows.
    Evicted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Present { timer: Timer, hand: Hand, face: Face },
    /// On its way out, and gone at `until`. It holds no place: the rest close up at once.
    Leaving { how: Exit, until: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub spec: Spec,
    pub phase: Phase,
}

impl Toast {
    pub fn present(&self) -> bool {
        matches!(self.phase, Phase::Present { .. })
    }

    pub fn confirmed(&self) -> bool {
        matches!(self.phase, Phase::Present { face: Face::Confirmed, .. })
    }

    /// Title and one action, nothing else: a single line.
    pub fn one_line(&self) -> bool {
        self.spec.desc.is_none()
    }
}

/// Whether the pointer is over the stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pointer {
    #[default]
    Away,
    Over,
}

/// Where the story's own pointer points, so a clip shows the hand that hovers, presses and
/// throws. Places are named, and the view finds them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Spot {
    /// Off the stack, by the composer.
    #[default]
    Rest,
    /// Over the stack's front toast.
    Stack,
    Close(u64),
    Body(u64),
    Action(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cursor {
    At(Spot),
    Pressing(Spot),
    /// Pressed on a toast's body and pulled `dx` points.
    Pulling { id: u64, dx: f32 },
    /// Let go there.
    LetGo { id: u64, dx: f32 },
}

impl Default for Cursor {
    fn default() -> Self {
        Cursor::At(Spot::Rest)
    }
}

pub enum Event {
    Show { spec: Spec, secs: Option<f64> },
    /// The clock reached a timer or a leaving toast's end.
    Tick,
    Hover(bool),
    Dismiss(u64),
    Grab(u64),
    /// The pointer is `dx` points from where it pressed.
    Drag(u64, f32),
    Release(u64),
    /// Its action was pressed.
    Act(u64),
}

#[derive(Default)]
pub struct Lab {
    pub dir: Direction,
    /// Oldest first; the last present one is in front.
    pub toasts: Vec<Toast>,
    issued: u64,
    pub pointer: Pointer,
    pub cursor: Cursor,
    /// The script's beat, under the stage.
    pub beat: &'static str,
    /// The script's toasts, in the order it showed them (the app's stack ids for `Current`).
    pub ids: Vec<u64>,
    /// The story is on its stage, and draws the app's toasts there itself.
    pub on_stage: bool,
}

/// A drag shown: 1:1 the way a toast may go (right), and dampened the other way, as Sonner
/// dampens it: `1 / (1.5 + |d| / 20)` of the pull, never more than the pull itself.
pub fn pull(dx: f32) -> f32 {
    if dx >= 0.0 {
        return dx;
    }
    let damp = dx / (1.5 + dx.abs() / 20.0);
    if damp.abs() < dx.abs() { damp } else { dx }
}

impl Lab {
    /// An empty stack on the story's stage, drawn as `dir`.
    pub fn staged(dir: Direction) -> Lab {
        Lab { dir, on_stage: true, ..Lab::default() }
    }

    pub fn present(&self) -> usize {
        self.toasts.iter().filter(|t| t.present()).count()
    }

    /// The front toast: the newest still showing.
    pub fn front(&self) -> Option<&Toast> {
        self.toasts.iter().rev().find(|t| t.present())
    }

    /// No timer runs: the pointer is over the stack or a hand has a toast.
    pub fn held(&self) -> bool {
        self.pointer == Pointer::Over
            || self.toasts.iter().any(|t| matches!(t.phase, Phase::Present { hand: Hand::Dragging { .. }, .. }))
    }

    /// Every toast lies at its own height: always in a column, under the pointer otherwise.
    pub fn expanded(&self) -> bool {
        self.dir == Direction::Column || (self.pointer == Pointer::Over && self.present() > 1)
    }

    /// When the next timer or leaving toast is due.
    pub fn next_due(&self) -> Option<f64> {
        self.toasts
            .iter()
            .filter_map(|t| match t.phase {
                Phase::Present { timer: Timer::Running { due, .. }, .. } => Some(due),
                Phase::Leaving { until, .. } => Some(until),
                Phase::Present { .. } => None,
            })
            .reduce(f64::min)
    }

    /// Steps the stack; returns the shown toast's id.
    pub fn step(&mut self, event: Event, now: f64) -> Option<u64> {
        let was = self.held();
        let mut shown = None;
        match event {
            Event::Show { spec, secs } => {
                self.issued += 1;
                let timer = match secs {
                    None => Timer::Forever,
                    Some(s) if was => Timer::Paused { left: s, total: s },
                    Some(s) => Timer::Running { due: now + s, total: s },
                };
                let phase = Phase::Present { timer, hand: Hand::Free, face: Face::Message };
                self.toasts.push(Toast { id: self.issued, spec, phase });
                shown = Some(self.issued);
                // A column shows every toast it holds, so the oldest gives up its place.
                if self.dir == Direction::Column && self.present() > VISIBLE {
                    if let Some(oldest) = self.toasts.iter().find(|t| t.present()).map(|t| t.id) {
                        self.leave(oldest, Exit::Evicted, now);
                    }
                }
            }
            Event::Tick => {
                let due: Vec<u64> = self
                    .toasts
                    .iter()
                    .filter(|t| matches!(t.phase, Phase::Present { timer: Timer::Running { due, .. }, .. } if now + 1e-3 >= due))
                    .map(|t| t.id)
                    .collect();
                for id in due {
                    self.leave(id, Exit::Expired, now);
                }
            }
            Event::Hover(inside) => self.pointer = if inside { Pointer::Over } else { Pointer::Away },
            Event::Dismiss(id) => self.leave(id, Exit::Dismissed, now),
            Event::Grab(id) => self.hand(id, Hand::Dragging { dx: 0.0, since: now, speed: 0.0, at: now }),
            Event::Drag(id, to) => {
                if let Some(Hand::Dragging { dx, since, speed, at }) = self.hand_of(id) {
                    let dt = (now - at) as f32;
                    let speed = if dt > 1e-4 { 0.5 * speed + 0.5 * (to - dx) / dt } else { speed };
                    self.hand(id, Hand::Dragging { dx: to, since, speed, at: now });
                }
            }
            Event::Release(id) => {
                if let Some(Hand::Dragging { dx, since, speed, .. }) = self.hand_of(id) {
                    let ms = ((now - since) * 1000.0).max(1.0) as f32;
                    if dx > 0.0 && (dx >= SWIPE || dx / ms > FLICK) {
                        // The throw carries on at the hand's speed: an ease-out starts 1.72
                        // times its average, so its length follows from the way left to go.
                        let secs = (1.72 * (W + 48.0) / speed.max(1.0)).clamp(0.16, 0.32);
                        self.leave(id, Exit::Swiped { dx, secs }, now);
                        // The island is one surface: throwing it clears what it held.
                        if self.dir == Direction::Island {
                            let rest: Vec<u64> = self.toasts.iter().filter(|t| t.present()).map(|t| t.id).collect();
                            for id in rest {
                                self.leave(id, Exit::Swiped { dx, secs }, now);
                            }
                        }
                    } else {
                        self.hand(id, Hand::Free);
                    }
                }
            }
            Event::Act(id) => match self.dir {
                // Sonner closes a toast whose action is pressed.
                Direction::Stack | Direction::Current => self.leave(id, Exit::Dismissed, now),
                _ => {
                    if let Some(Phase::Present { timer, face, .. }) = self.toasts.iter_mut().find(|t| t.id == id).map(|t| &mut t.phase) {
                        *face = Face::Confirmed;
                        *timer = if was {
                            Timer::Paused { left: CONFIRMED, total: CONFIRMED }
                        } else {
                            Timer::Running { due: now + CONFIRMED, total: CONFIRMED }
                        };
                    }
                }
            },
        }
        self.toasts.retain(|t| !matches!(t.phase, Phase::Leaving { until, .. } if now + 1e-3 >= until));
        self.retime(was, now);
        shown
    }

    fn hand_of(&self, id: u64) -> Option<Hand> {
        self.toasts.iter().find(|t| t.id == id).and_then(|t| match t.phase {
            Phase::Present { hand, .. } => Some(hand),
            Phase::Leaving { .. } => None,
        })
    }

    fn hand(&mut self, id: u64, to: Hand) {
        if let Some(Phase::Present { hand, .. }) = self.toasts.iter_mut().find(|t| t.id == id).map(|t| &mut t.phase) {
            *hand = to;
        }
    }

    fn leave(&mut self, id: u64, how: Exit, now: f64) {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id && t.present()) {
            t.phase = Phase::Leaving { how, until: now + LEAVE };
        }
    }

    /// Pauses every timer as the stack is held and resumes each with what it had left, as
    /// Sonner does while `expanded || interacting`.
    fn retime(&mut self, was: bool, now: f64) {
        let held = self.held();
        for t in &mut self.toasts {
            let Phase::Present { timer, .. } = &mut t.phase else { continue };
            *timer = match (*timer, was, held) {
                (Timer::Running { due, total }, false, true) => Timer::Paused { left: (due - now).max(0.0), total },
                (Timer::Paused { left, total }, true, false) => Timer::Running { due: now + left, total },
                (timer, ..) => timer,
            };
        }
    }
}