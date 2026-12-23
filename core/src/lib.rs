//! Motor de captura: dispositivos, pipeline y estado. No depende de la UI.

mod backend;
mod engine;
mod format;
mod stats;
mod system;
mod test_source;

pub use backend::{
    AudioInput, CaptureBackend, Inventory, OnChange, SourceFactory, VideoDevice, Watch,
};
pub use engine::{
    AudioChoice, Command, Engine, Event, Preferences, State, Status, VideoOutput, VideoSink,
};
pub use format::{Codec, FormatMenu, VideoFormat, rate_label};
pub use stats::{FrameStats, StatsReport};
pub use system::SystemBackend;
pub use test_source::TestBackend;
