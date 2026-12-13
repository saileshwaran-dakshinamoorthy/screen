//! Synchronous, bounded HTTPS control-plane requests through Windows WinHTTP.
use serde_json::Value;
use std::{error::Error, ffi::c_void, io, mem::size_of, net::IpAddr, ptr};
use windows::{
    core::{w, PCWSTR},
    Win32::Networking::WinHttp::*,
};

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
struct Internet(*mut c_void);
impl Internet {
    fn owned(value: *mut c_void) -> Result<Self> {
        if value.is_null() {
            Err(windows::core::Error::from_thread().into())
        } else {
            Ok(Self(value))
        }
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: Owns a live synchronous WinHTTP handle, never shared.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub struct Client {
    connection: Internet,
    _session: Internet,
    pub host: String,
    pub port: u16,
    origin: String,
    secure: bool,
    logged_in: bool,
    pub lease: Option<String>,
}
// SAFETY: WinHTTP synchronous handles may move between threads. This client
// has one owner, exposes no Clone/Sync, and never performs concurrent requests.
unsafe impl Send for Client {}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
pub fn invalid(message: &str) -> Box<dyn Error> {
    io::Error::other(message).into()
}

impl Client {
    pub fn open(origin: &str) -> Result<Self> {
        if origin.len() > 2048 || origin.contains(['\0', '\r', '\n']) {
            return Err(invalid("invalid API origin"));
        }
        let origin = origin.trim_end_matches('/').to_owned();
        let encoded: Vec<_> = origin.encode_utf16().collect();
        let mut components = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX,
            dwUrlPathLength: u32::MAX,
            dwUserNameLength: u32::MAX,
            dwPasswordLength: u32::MAX,
            dwExtraInfoLength: u32::MAX,
            ..Default::default()
        };
        // SAFETY: CrackUrl returns slices into encoded, which stays live until
        // all components are copied. No borrowed pointer escapes this block.
        unsafe {
            WinHttpCrackUrl(&encoded, 0, &mut components)?;
            if components.lpszHostName.0.is_null()
                || components.dwHostNameLength == 0
                || components.dwHostNameLength > 2048
            {
                return Err(invalid("API origin requires a hostname"));
            }
            let host = String::from_utf16(std::slice::from_raw_parts(
                components.lpszHostName.0,
                components.dwHostNameLength as usize,
            ))?;
            let secure = components.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
            let loopback = host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
            if (!secure && (components.nScheme != WINHTTP_INTERNET_SCHEME_HTTP || !loopback))
                || components.dwUserNameLength != 0
                || components.dwPasswordLength != 0
                || components.dwUrlPathLength != 0
                || components.dwExtraInfoLength != 0
            {
                return Err(invalid("use an HTTPS origin without a path or credentials; HTTP is allowed only on loopback"));
            }
            let session = Internet::owned(WinHttpOpen(
                w!("GuideBot/0.1"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 3000, 3000, 3000, 3000)?;
            let host_wide = wide(&host);
            let connection = Internet::owned(WinHttpConnect(
                session.0,
                PCWSTR(host_wide.as_ptr()),
                components.nPort,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                host,
                port: components.nPort,
                origin,
                secure,
                logged_in: false,
                lease: None,
            })
        }
    }

    pub fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        if !path.starts_with("/api/") || path.len() > 256 || path.contains(['\0', '\r', '\n']) {
            return Err(invalid("invalid API path"));
        }
        let mut payload = body
            .map(serde_json::to_vec)
            .transpose()?
            .unwrap_or_default();
        if payload.len() > 32 * 1024 {
            return Err(invalid("API request exceeds limit"));
        }
        let result = self.exchange(method, path, &payload);
        payload.fill(0);
        result
    }
    fn exchange(&self, method: &str, path: &str, payload: &[u8]) -> Result<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let method = wide(method);
        let path = wide(path);
        let headers: Vec<_> = format!(
            "Content-Type: application/json\r\nOrigin: {}\r\n",
            self.origin
        )
        .encode_utf16()
        .collect();
        // SAFETY: All buffers remain live through the synchronous request.
        // TLS validation remains enabled and redirects are explicitly refused.
        unsafe {
            let request = Internet::owned(WinHttpOpenRequest(
                self.connection.0,
                PCWSTR(method.as_ptr()),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                if self.secure {
                    WINHTTP_FLAG_SECURE
                } else {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                },
            ))?;
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()),
            )?;
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                Some(&WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH.to_ne_bytes()),
            )?;
            WinHttpSendRequest(
                request.0,
                Some(&headers),
                if payload.is_empty() {
                    None
                } else {
                    Some(payload.as_ptr().cast())
                },
                payload.len() as u32,
                payload.len() as u32,
                0,
            )?;
            WinHttpReceiveResponse(request.0, ptr::null_mut())?;
            let mut status = 0u32;
            let mut length = size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut length,
                ptr::null_mut(),
            )?;
            let mut bytes = Vec::with_capacity(4096);
            loop {
                if std::time::Instant::now() >= deadline {
                    return Err(invalid("API response deadline elapsed"));
                }
                let mut chunk = [0; 4096];
                let mut received = 0;
                WinHttpReadData(
                    request.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as u32,
                    &mut received,
                )?;
                if received == 0 {
                    break;
                }
                if bytes.len() + received as usize > 32 * 1024 {
                    return Err(invalid("API response exceeds limit"));
                }
                bytes.extend_from_slice(&chunk[..received as usize]);
            }
            if !(200..300).contains(&status) {
                let message = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| format!("API request failed ({status})"));
                return Err(invalid(&message));
            }
            if status == 204 {
                Ok(Value::Null)
            } else {
                Ok(serde_json::from_slice(&bytes)?)
            }
        }
    }
    pub fn login(&mut self, email: &str, password: &str) -> Result<Value> {
        let result = self.request(
            "POST",
            "/api/login",
            Some(&serde_json::json!({"email":email,"password":password})),
        )?;
        self.logged_in = true;
        Ok(result)
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        if self.logged_in {
            if let Some(id) = &self.lease {
                let _ = self.request("DELETE", &format!("/api/sessions/{id}"), None);
            }
            let _ = self.request("POST", "/api/logout", None);
        }
    }
}
