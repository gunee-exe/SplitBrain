//! Finding runs in which the cluster breaks a rule, making them small, and telling what
//! happened in them. The `splitbrain` command line is built on this, and so is the web page.
//!
//! - [`hunt()`] searches seeds, in parallel, and reports the lowest one that fails.
//! - [`Shrinker`] reduces a failing scenario to a small one that breaks the same rule.
//! - [`story()`] retells a run as a short timeline, [`account()`] writes it out.
//! - [`permalink()`] turns a scenario into a link to the web page, [`decode`] back.
//! - [`measure`] does all of it for one bug and keeps the numbers.
mod account;
mod hunt;
mod permalink;
mod shrink;
mod zoo;

pub use account::{account, investigate, story, verdict, Beat, Kind, Story, Weight};
pub use hunt::{hunt, Found, Hunt, HuntOutcome, HuntStats};
pub use permalink::{decode, encode, permalink, BadLink};
pub use shrink::{shrink, Progress, Shrinker, Size};
pub use zoo::{markdown, measure, ZooPlan, ZooRow};
