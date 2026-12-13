//! Wake the encoder on MF events without a timer-based polling loop.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Weak,
    },
    time::Instant,
};
use windows::{
    core::{implement, Error, IUnknownImpl, Ref, Result},
    Win32::{
        Foundation::{E_FAIL, E_NOTIMPL},
        Media::MediaFoundation::*,
        System::Com::{IAgileObject, IAgileObject_Impl},
    },
};

struct Source {
    generator: IMFMediaEventGenerator,
    closed: AtomicBool,
}
// SAFETY: This source is used only for an asynchronous, unlocked hardware MFT
// in the MTA. Its event generator is free-threaded; all Rust state is atomic.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

#[implement(IMFAsyncCallback, IAgileObject)]
struct Callback {
    source: Weak<Source>,
    sender: mpsc::SyncSender<Result<u32>>,
}
impl IAgileObject_Impl for Callback_Impl {}
impl IMFAsyncCallback_Impl for Callback_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> Result<()> {
        let Some(source) = self.source.upgrade() else {
            return Ok(());
        };
        // SAFETY: The result belongs to this generator's single outstanding
        // BeginGetEvent. Holding source keeps it alive through EndGetEvent.
        unsafe {
            let event = source.generator.EndGetEvent(result.ok()?);
            let result = event.and_then(|event| {
                event.GetStatus()?.ok()?;
                event.GetType()
            });
            if source.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            if self.sender.try_send(result).is_err() {
                source.closed.store(true, Ordering::Release);
                return Ok(());
            }
            if let Err(error) = source
                .generator
                .BeginGetEvent(&self.to_interface::<IMFAsyncCallback>(), None)
            {
                source.closed.store(true, Ordering::Release);
                let _ = self.sender.try_send(Err(error));
            }
        }
        Ok(())
    }
}
pub struct Events {
    source: Arc<Source>,
    receiver: mpsc::Receiver<Result<u32>>,
}
impl Events {
    pub fn open(generator: IMFMediaEventGenerator) -> Result<Self> {
        let source = Arc::new(Source {
            generator,
            closed: AtomicBool::new(false),
        });
        let (sender, receiver) = mpsc::sync_channel(16);
        let callback: IMFAsyncCallback = Callback {
            source: Arc::downgrade(&source),
            sender,
        }
        .into();
        // SAFETY: Source outlives the registration. The callback holds a Weak
        // reference to avoid a generator/callback ownership cycle.
        unsafe {
            source.generator.BeginGetEvent(&callback, None)?;
        }
        Ok(Self { source, receiver })
    }
    pub fn close(&self) {
        self.source.closed.store(true, Ordering::Release);
    }
    pub fn receive(&self, deadline: Instant) -> Result<u32> {
        self.receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| Error::new(E_FAIL, "hardware MFT event wait timed out or closed"))?
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        self.close();
    }
}

#[implement(IMFAsyncCallback, IAgileObject)]
struct Released {
    pending: Arc<std::sync::Mutex<Vec<remote_capture::EncoderLease>>>,
}
impl IAgileObject_Impl for Released_Impl {}
impl IMFAsyncCallback_Impl for Released_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
    fn Invoke(&self, _: Ref<IMFAsyncResult>) -> Result<()> {
        // Each registered sample contributes one equivalent read lease for
        // this texture. Release only when MF releases its final sample owner.
        self.pending.lock().unwrap().pop();
        Ok(())
    }
}
struct Track {
    texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pending: Arc<std::sync::Mutex<Vec<remote_capture::EncoderLease>>>,
    callback: IMFAsyncCallback,
}
pub struct TrackedInputs {
    tracks: Vec<Track>,
}
impl TrackedInputs {
    pub fn new() -> Self {
        Self {
            tracks: Vec::with_capacity(8),
        }
    }
    pub fn sample(&mut self, frame: &remote_capture::Nv12Frame) -> Result<IMFSample> {
        use windows::core::Interface;
        let index = match self
            .tracks
            .iter()
            .position(|track| track.texture.as_raw() == frame.texture().as_raw())
        {
            Some(index) => index,
            None => {
                if self.tracks.len() == 8 {
                    return Err(Error::new(E_FAIL, "encoder input texture limit reached"));
                }
                let pending = Arc::new(std::sync::Mutex::new(Vec::with_capacity(16)));
                let callback = Released {
                    pending: pending.clone(),
                }
                .into();
                self.tracks.push(Track {
                    texture: frame.texture().clone(),
                    pending,
                    callback,
                });
                self.tracks.len() - 1
            }
        };
        let track = &self.tracks[index];
        // SAFETY: A tracked sample supports IMFSample. Callback state contains
        // only Send lease tokens; it never accesses the UI-thread scaler.
        unsafe {
            let tracked = MFCreateTrackedSample()?;
            let sample = tracked.cast()?;
            {
                let mut pending = track.pending.lock().unwrap();
                if pending.len() == 16 {
                    return Err(Error::new(
                        E_FAIL,
                        "too many outstanding encoder input samples",
                    ));
                }
                pending.push(frame.encoder_lease());
            }
            if let Err(error) = tracked.SetAllocator(&track.callback, None) {
                track.pending.lock().unwrap().pop();
                return Err(error);
            }
            Ok(sample)
        }
    }
}
