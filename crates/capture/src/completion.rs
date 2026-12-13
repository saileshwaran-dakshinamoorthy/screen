use std::time::{Duration, Instant};
use windows::{
    core::{Error, Interface, Result},
    Win32::{
        Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_OBJECT_0},
        Graphics::Direct3D11::*,
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
};

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the unnamed event returned by CreateEventW.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
enum Kind {
    Fence {
        fence: ID3D11Fence,
        context: ID3D11DeviceContext4,
        event: Event,
        value: u64,
    },
    Query(ID3D11Query),
}
pub struct Completion {
    kind: Kind,
    usable: bool,
}
impl Completion {
    pub fn open(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self> {
        // SAFETY: Every interface and output slot belongs to this device. Fences
        // are capability-tested; older drivers retain the event-query fallback.
        let fence = unsafe {
            (|| -> Result<Kind> {
                let device: ID3D11Device5 = device.cast()?;
                let context: ID3D11DeviceContext4 = context.cast()?;
                let mut fence = None;
                device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?;
                let fence = fence.ok_or_else(|| Error::new(E_FAIL, "D3D11 returned no fence"))?;
                let event = Event(CreateEventW(None, false, false, None)?);
                Ok(Kind::Fence {
                    fence,
                    context,
                    event,
                    value: 0,
                })
            })()
        };
        let kind = match fence {
            Ok(fence) => fence,
            Err(_) => {
                let mut query = None;
                // SAFETY: The descriptor and writable output slot remain live.
                unsafe {
                    device.CreateQuery(
                        &D3D11_QUERY_DESC {
                            Query: D3D11_QUERY_EVENT,
                            MiscFlags: 0,
                        },
                        Some(&mut query),
                    )?;
                }
                Kind::Query(
                    query.ok_or_else(|| Error::new(E_FAIL, "D3D11 returned no event query"))?,
                )
            }
        };
        Ok(Self { kind, usable: true })
    }
    pub fn wait(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        if !self.usable {
            return Err(Error::new(
                E_FAIL,
                "GPU completion requires reinitialization",
            ));
        }
        self.usable = false;
        // SAFETY: Signaling follows the blit on the same device/context. Waiting
        // retains the captured source until the GPU has finished reading it.
        let result = unsafe {
            match &mut self.kind {
                Kind::Fence {
                    fence,
                    context: fence_context,
                    event,
                    value,
                } => (|| {
                    *value = value
                        .checked_add(1)
                        .filter(|value| *value != u64::MAX)
                        .ok_or_else(|| Error::new(E_FAIL, "GPU fence value exhausted"))?;
                    fence.SetEventOnCompletion(*value, event.0)?;
                    fence_context.Signal(&*fence, *value)?;
                    context.Flush();
                    if WaitForSingleObject(event.0, 250) != WAIT_OBJECT_0 {
                        return Err(Error::new(E_FAIL, "GPU fence timed out"));
                    }
                    let completed = fence.GetCompletedValue();
                    if completed < *value || completed == u64::MAX {
                        return Err(Error::new(E_FAIL, "GPU fence failed or device was removed"));
                    }
                    Ok(())
                })(),
                Kind::Query(query) => (|| {
                    context.End(&*query);
                    context.Flush();
                    let start = Instant::now();
                    loop {
                        let mut complete = windows::core::BOOL(0);
                        context.GetData(
                            &*query,
                            Some((&mut complete as *mut windows::core::BOOL).cast()),
                            4,
                            D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                        )?;
                        if complete.as_bool() {
                            return Ok(());
                        }
                        if start.elapsed() >= Duration::from_millis(250) {
                            return Err(Error::new(E_FAIL, "GPU scaling timed out"));
                        }
                        if start.elapsed() < Duration::from_micros(200) {
                            std::hint::spin_loop();
                        } else {
                            std::thread::sleep(Duration::from_micros(100));
                        }
                    }
                })(),
            }
        };
        self.usable = result.is_ok();
        result
    }
}
