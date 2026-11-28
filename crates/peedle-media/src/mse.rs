use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct MseBufferState {
    pub video_mime: String,
    pub video_bytes: Vec<u8>,
    pub audio_mime: String,
    pub audio_bytes: Vec<u8>,
    pub duration: f64,
    pub video_buffered_end: f64,
    pub audio_buffered_end: f64,
    pub ended: bool,
    pub version: u64,
    pub playing: bool,
    pub current_time: f64,
    pub seek_request: Option<f64>,
    pub volume: f32,
    pub muted: bool,
    pub playback_rate: f32,
    pub video_width: u32,
    pub video_height: u32,
    pub ready_state: u8,
    pub network_state: u8,
    pub fired_loadedmetadata: bool,
    pub fired_canplay: bool,
    pub has_active_player: bool,
}

impl Default for MseBufferState {
    fn default() -> Self {
        Self {
            video_mime: String::new(),
            video_bytes: Vec::new(),
            audio_mime: String::new(),
            audio_bytes: Vec::new(),
            duration: f64::NAN,
            video_buffered_end: 0.0,
            audio_buffered_end: 0.0,
            ended: false,
            version: 0,
            playing: false,
            current_time: 0.0,
            seek_request: None,
            volume: 1.0,
            muted: false,
            playback_rate: 1.0,
            video_width: 0,
            video_height: 0,
            ready_state: 0,
            network_state: 0,
            fired_loadedmetadata: false,
            fired_canplay: false,
            has_active_player: false,
        }
    }
}

impl MseBufferState {
    pub fn buffered_end(&self) -> f64 {
        match (self.video_buffered_end > 0.0, self.audio_buffered_end > 0.0) {
            (true, true) => self.video_buffered_end.min(self.audio_buffered_end),
            (true, false) => self.video_buffered_end,
            (false, true) => self.audio_buffered_end,
            (false, false) => 0.0,
        }
    }
}

pub type SharedMseStream = Arc<Mutex<MseBufferState>>;
