//! Per-view capture only. No desktop loopback, microphone, disk recording or
//! audio history. CEF suppresses speaker output while a loopback is attached.
use super::*;

const RATE: usize = 16000;
const MAX_SAMPLES: usize = 31 * RATE;

#[derive(Default)]
pub(super) struct Tap {
    muted: bool,
    streaming: bool,
    samples: Option<Vec<i16>>,
    error: Option<String>,
}

impl Tap {
    pub(super) fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn append(&mut self, block: &[f32]) {
        if let Some(samples) = self.samples.as_mut() {
            samples.extend(
                block
                    .iter()
                    .take(MAX_SAMPLES - samples.len())
                    .map(|x| (x.clamp(-1., 1.) * 32767.) as i16),
            );
        }
    }

    pub(super) fn start(&mut self) -> Result<bool, String> {
        if self.samples.is_some() {
            return Err("Audio capture already running on this tab".into());
        }
        if !self.streaming {
            return Ok(false);
        }
        self.samples = Some(Vec::with_capacity(MAX_SAMPLES));
        self.error = None;
        Ok(true)
    }

    pub(super) fn cancel(&mut self) {
        self.samples = None;
    }

    pub(super) fn finish(&mut self) -> Result<Vec<i16>, String> {
        let samples = self
            .samples
            .take()
            .ok_or("Capture ended with the old page")?;
        if let Some(err) = self.error.take() {
            return Err(err);
        }
        if samples.is_empty() {
            return Err("No audio arrived during capture".into());
        }
        Ok(samples)
    }
}

wrap_audio_handler! {
    pub(super) struct TabAudio { tap: Arc<Mutex<Tap>> }
    impl AudioHandler {
        fn audio_parameters(&self, _browser:Option<&mut Browser>, params:Option<&mut AudioParameters>)->i32{
            let Some(params)=params else {return 0};
            // CEF asks when playback starts. Never redirect audible user tabs.
            if !self.tap.lock().is_ok_and(|tap|tap.muted){return 0}
            params.channel_layout=ChannelLayout::LAYOUT_MONO;
            params.sample_rate=RATE as i32;
            params.frames_per_buffer=512;
            1
        }
        fn on_audio_stream_started(&self, _browser:Option<&mut Browser>, params:Option<&AudioParameters>, channels:i32){
            if let Ok(mut tap)=self.tap.lock(){
                tap.streaming=channels==1 && params.is_some_and(|p|p.sample_rate==RATE as i32);
            }
        }
        fn on_audio_stream_packet(&self, _browser:Option<&mut Browser>, data:*mut *const f32, frames:i32, _pts:i64){
            if data.is_null() || !(1..=65536).contains(&frames){return}
            let Ok(mut tap)=self.tap.lock() else {return};
            if !tap.streaming || tap.samples.is_none(){return}
            // SAFETY: CEF supplies one plane per channel, valid for this callback
            // only. We negotiated mono and verified it on stream start.
            let plane=unsafe{*data};
            if !plane.is_null(){
                tap.append(unsafe{std::slice::from_raw_parts(plane,frames as usize)});
            }
        }
        fn on_audio_stream_stopped(&self, _browser:Option<&mut Browser>){
            if let Ok(mut tap)=self.tap.lock(){tap.streaming=false;}
        }
        fn on_audio_stream_error(&self, _browser:Option<&mut Browser>, message:Option<&CefString>){
            if let Ok(mut tap)=self.tap.lock(){
                tap.streaming=false;
                tap.error=Some(message.map(|s|s.to_string()).unwrap_or_else(||"CEF audio failure".into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tap_is_per_view_on_demand_and_bounded() {
        let mut tap = Tap::default();
        assert!(!tap.start().unwrap());
        tap.streaming = true;
        tap.append(&[0.5]);
        assert!(tap.start().unwrap());
        assert!(tap.start().is_err());
        tap.append(&[-2., 0., 2.]);
        assert_eq!(tap.finish().unwrap(), [-32767, 0, 32767]);
        assert!(tap.start().unwrap());
        tap.append(&vec![0.; MAX_SAMPLES + 1]);
        assert_eq!(tap.finish().unwrap().len(), MAX_SAMPLES);
        assert!(tap.samples.is_none());
    }
}
