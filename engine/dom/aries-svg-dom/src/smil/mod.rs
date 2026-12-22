//! SVG SMIL animation (`<animate>`, `<set>`, `<animateTransform>`,
//! `<animateMotion>`) as a DOM-free time container.
//!
//! - `clock`: clock values and `begin` / `end` lists (offset, syncbase, event).
//! - `spec`: the parsed attributes of one animation element.
//! - `value`, `function`: typed values, `calcMode`, `keyTimes`, `keySplines`,
//!   `additive`, `accumulate`.
//! - `timing`: simple/active duration, repeat and fill.
//! - `motion`: `<animateMotion>` paths, `mpath`, `rotate="auto"`.
//! - `engine`: intervals, instance times, the animation sandwich, and the
//!   `SVGAnimationElement` / `SVGSVGElement` timing controls.

mod clock;
mod engine;
mod function;
mod motion;
mod spec;
mod timing;
mod value;

pub use clock::{TimeSpec, parse_clock_value, parse_time_list};
pub use engine::{AttrChange, Evaluation, SmilEngine, SmilEvent, SmilEventKind};
pub use spec::{AnimationKind, AnimationSpec, CalcMode, Fill, MotionRotate, Restart, TimingSpec};
pub use value::Value as SmilValue;
