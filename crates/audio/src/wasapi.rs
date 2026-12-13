use crate::{MonoFrame, FRAME_SAMPLES};
use std::{collections::VecDeque, mem::ManuallyDrop, sync::mpsc, time::Duration};
use windows::{
    core::{implement, Error, Interface, Ref, Result, HRESULT},
    Win32::{
        Foundation::{E_FAIL, E_NOTIMPL},
        Media::Audio::*,
        System::{
            Com::StructuredStorage::{
                PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
            },
            Com::{CoCreateInstance, IAgileObject, IAgileObject_Impl, BLOB, CLSCTX_ALL},
            Threading::GetCurrentProcessId,
            Variant::VT_BLOB,
        },
    },
};

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 1,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 96_000,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn endpoint(capture: bool) -> Result<IAudioClient> {
    // SAFETY: The caller initialized COM on this thread.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device =
            devices.GetDefaultAudioEndpoint(if capture { eCapture } else { eRender }, eConsole)?;
        device.Activate(CLSCTX_ALL, None)
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Completion {
    completed: mpsc::SyncSender<std::result::Result<usize, HRESULT>>,
    // Keep blob backing storage alive until Windows releases the completion object.
    _parameters: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
}
impl IAgileObject_Impl for Completion_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> Result<()> {
        let operation = operation.ok()?;
        let mut result = HRESULT(0);
        let mut interface = None;
        // SAFETY: Windows calls this agile callback on the MTA. The returned
        // IAudioClient reference is moved to the caller's MTA through the channel.
        unsafe {
            operation.GetActivateResult(&mut result, &mut interface)?;
            let value = match result.ok().and_then(|()| {
                interface
                    .ok_or_else(|| Error::new(E_FAIL, "audio activation returned no interface"))
            }) {
                Ok(interface) => interface
                    .cast::<IAudioClient>()
                    .map(|client| client.into_raw() as usize)
                    .map_err(|error| error.code()),
                Err(error) => Err(error.code()),
            };
            if let Err(mpsc::SendError(Ok(raw))) = self.completed.send(value) {
                drop(IAudioClient::from_raw(raw as *mut _));
            }
        }
        Ok(())
    }
}

fn excluded_process_client() -> Result<IAudioClient> {
    // SAFETY: The process identifier is local. The exclusion struct outlives
    // asynchronous activation through the completion object's owned box.
    unsafe {
        let parameters = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: GetCurrentProcessId(),
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        });
        let blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&*parameters as *const AUDIOCLIENT_ACTIVATION_PARAMS)
                .cast_mut()
                .cast(),
        };
        // This VT_BLOB borrows Rust-owned storage. PROPVARIANT's normal Drop
        // calls PropVariantClear, which would incorrectly CoTaskMemFree it.
        // The completion object owns and frees the backing Box instead.
        let variant = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    Anonymous: PROPVARIANT_0_0_0 { blob },
                    ..Default::default()
                }),
            },
        });
        let (completed, receive) = mpsc::sync_channel(1);
        let completion: IActivateAudioInterfaceCompletionHandler = Completion {
            completed,
            _parameters: parameters,
        }
        .into();
        let _operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &completion,
        )?;
        let raw = receive
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| {
                Error::new(
                    E_NOTIMPL,
                    "process-loopback activation timed out or is unavailable",
                )
            })?
            .map_err(Error::from_hresult)?;
        Ok(IAudioClient::from_raw(raw as *mut _))
    }
}

pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pending: VecDeque<f32>,
    pub discarded_samples: u64,
}

impl Capture {
    pub fn microphone() -> Result<Self> {
        Self::open(endpoint(true)?, false)
    }
    /// Entire speaker endpoint, including other apps and Guide Bot's playback.
    pub fn speaker_reference() -> Result<Self> {
        Self::open(endpoint(false)?, true)
    }
    /// Available on Windows build 20348+. Never substitute unfiltered loopback
    /// here, because that would retransmit Guide Bot's own remote playback.
    pub fn system_excluding_self() -> Result<Self> {
        Self::open(excluded_process_client()?, true)
    }

    fn open(client: IAudioClient, loopback: bool) -> Result<Self> {
        // SAFETY: The PCM descriptor is valid during Initialize. Conversion
        // requests 48 kHz mono even when the endpoint's native mix differs.
        unsafe {
            let mut flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 300_000, 0, &format(), None)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                pending: VecDeque::with_capacity(4800),
                discarded_samples: 0,
            })
        }
    }

    pub fn read_frame(&mut self) -> Result<Option<MonoFrame>> {
        // SAFETY: GetBuffer owns each packet until ReleaseBuffer. SILENT packets
        // may use a null pointer and are filled with zeros without dereferencing.
        unsafe {
            while self.capture.GetNextPacketSize()? != 0 {
                let mut data = std::ptr::null_mut();
                let mut count = 0;
                let mut flags = 0;
                self.capture
                    .GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
                if count > 48_000 {
                    self.capture.ReleaseBuffer(count)?;
                    return Err(Error::new(E_FAIL, "unexpected WASAPI packet size"));
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if !silent && data.is_null() {
                    self.capture.ReleaseBuffer(count)?;
                    return Err(Error::new(E_FAIL, "WASAPI returned a null audio packet"));
                }
                for index in 0..count as usize {
                    if self.pending.len() == 4800 {
                        self.pending.pop_front();
                        self.discarded_samples += 1;
                    }
                    let sample = if silent {
                        0.0
                    } else {
                        f32::from(data.cast::<i16>().add(index).read_unaligned()) / 32768.0
                    };
                    self.pending.push_back(sample);
                }
                self.capture.ReleaseBuffer(count)?;
            }
        }
        if self.pending.len() < FRAME_SAMPLES {
            return Ok(None);
        }
        Ok(Some(std::array::from_fn(|_| {
            self.pending.pop_front().expect("complete frame")
        })))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: The live client was started by this object.
        let _ = unsafe { self.client.Stop() };
    }
}

pub struct Render {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
}
impl Render {
    pub fn open() -> Result<Self> {
        let client = endpoint(false)?;
        // SAFETY: The format is live during initialization and the service
        // belongs to this audio client.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                300_000,
                0,
                &format(),
                None,
            )?;
            let capacity = client.GetBufferSize()?;
            let render = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                render,
                capacity,
            })
        }
    }

    pub fn write_frame(&mut self, frame: &MonoFrame) -> Result<bool> {
        // SAFETY: Padding is checked before requesting 480 writable PCM frames.
        // The entire buffer is initialized before releasing it to the audio engine.
        unsafe {
            let padding = self.client.GetCurrentPadding()?;
            if self.capacity.saturating_sub(padding) < FRAME_SAMPLES as u32 {
                return Ok(false);
            }
            let data = self.render.GetBuffer(FRAME_SAMPLES as u32)?.cast::<i16>();
            for (index, &sample) in frame.iter().enumerate() {
                let sample = if sample.is_finite() {
                    sample.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                data.add(index).write_unaligned((sample * 32767.0) as i16);
            }
            self.render.ReleaseBuffer(FRAME_SAMPLES as u32, 0)?;
            Ok(true)
        }
    }
}
impl Drop for Render {
    fn drop(&mut self) {
        // SAFETY: The live render client was started by this object.
        let _ = unsafe { self.client.Stop() };
    }
}
