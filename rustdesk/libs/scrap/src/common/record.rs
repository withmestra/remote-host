//! Mestra Remote does not record sessions, and the `webm` muxer (rust-webm, no licence file) is gone. The recorder and
//! hardware muxer that lived here are deleted; this keeps the types the video service and the controller code still name so they
//! compile. `Recorder::new` always fails, so no recorder ever exists.
use base::message_proto::{video_frame, Message};
use hbb_common::{bail, ResultType};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone)]
pub struct RecorderContext {
    pub server: bool,
    pub id: String,
    pub dir: String,
    pub display_idx: usize,
    pub camera: bool,
    pub tx: Option<Sender<RecordState>>,
}

#[derive(Debug)]
pub enum RecordState {
    NewFile(String),
    NewFrame,
    WriteTail,
    RemoveFile,
}

pub struct Recorder;

impl Recorder {
    pub fn new(_ctx: RecorderContext) -> ResultType<Self> {
        bail!("recording is not part of Mestra Remote")
    }

    pub fn write_message(&mut self, _msg: &Message, _w: usize, _h: usize) {}

    pub fn write_frame(
        &mut self,
        _frame: &video_frame::Union,
        _w: usize,
        _h: usize,
    ) -> ResultType<()> {
        Ok(())
    }
}
