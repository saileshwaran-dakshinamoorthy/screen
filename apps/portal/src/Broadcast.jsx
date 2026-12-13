import React, { useEffect, useRef, useState } from "react";
import { ThemeSwitch } from "./ThemeSwitch.jsx";

async function localSignal(peer, description, signal) {
  await peer.setLocalDescription(description);
  if (peer.iceGatheringState !== "complete") {
    await new Promise((resolve, reject) => {
      const finished = () => {
        if (peer.iceGatheringState === "complete") done();
      };
      const cancelled = () => done(signal.reason);
      const timer = setTimeout(() => done(new Error("Network discovery timed out. Start a new broadcast.")), 12_000);
      function done(error) {
        clearTimeout(timer);
        peer.removeEventListener("icegatheringstatechange", finished);
        signal.removeEventListener("abort", cancelled);
        if (error) reject(error);
        else resolve();
      }
      peer.addEventListener("icegatheringstatechange", finished);
      signal.addEventListener("abort", cancelled);
      if (signal.aborted) cancelled();
      else finished();
    });
  }
  return { sdp: peer.localDescription.sdp };
}

export function Broadcast({ mode, api, Field }) {
  const sender = mode === "sender";
  const title = sender ? "Sender" : "Receiver";
  const [account, setAccount] = useState(null);
  const [room, setRoom] = useState(null);
  const [stream, setStream] = useState(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const video = useRef(null);
  const capture = useRef(null);

  useEffect(() => {
    api("/me").then(user => { if (user.role === "viewer") setAccount(user); })
      .catch(failure => { if (failure.status !== 401) setError(failure.message); })
      .finally(() => setLoading(false));
  }, [api]);

  useEffect(() => {
    if (video.current) video.current.srcObject = stream;
  }, [stream]);
  useEffect(() => () => capture.current?.getTracks().forEach(track => track.stop()), []);

  const roomPath = room && "/broadcast/sessions/" + room.id;
  useEffect(() => {
    if (!roomPath) return;
    const lifetime = new AbortController();
    let peer, timer, published = false, answered = false;
    function stop() {
      lifetime.abort();
      clearTimeout(timer);
      peer?.close();
      capture.current?.getTracks().forEach(track => track.stop());
      capture.current = null;
    }
    function fail(error) {
      if (lifetime.signal.aborted) return;
      stop();
      setRoom(null);
      setStream(null);
      setStatus("");
      setError(error.message);
      if (error.status === 401) setAccount(null);
      void api(roomPath, "DELETE").catch(() => {});
    }
    async function poll() {
      try {
        const state = await api(roomPath);
        if (lifetime.signal.aborted) return;
        if (state.status === "approved" && !peer) {
          setStatus("Approved. Connecting…");
          const ice = await api("/desktop/ice");
          if (lifetime.signal.aborted) return;
          const iceServers = [];
          if (ice.stunServer) iceServers.push({ urls: "stun:" + ice.stunServer });
          if (ice.turn) iceServers.push({
            urls: "turn:" + ice.turn.server + "?transport=udp",
            username: ice.turn.username, credential: ice.turn.password
          });
          peer = new RTCPeerConnection({ iceServers });
          peer.onconnectionstatechange = () => {
            if (lifetime.signal.aborted) return;
            if (peer.connectionState === "connected") setStatus(sender ? "Sharing your screen" : "Receiving the Sender’s screen");
            if (peer.connectionState === "failed") fail(new Error("The media connection failed. Start a new broadcast."));
          };
          if (sender) {
            for (const track of capture.current.getTracks()) peer.addTrack(track, capture.current);
          } else {
            peer.ontrack = event => { if (!lifetime.signal.aborted) setStream(event.streams[0]); };
          }
        }
        if (peer && sender && !published) {
          const signal = await localSignal(peer, await peer.createOffer(), lifetime.signal);
          if (lifetime.signal.aborted) return;
          await api(roomPath + "/offer", "PUT", signal);
          published = true;
        }
        if (peer && !sender && state.offer && !published) {
          await peer.setRemoteDescription({ type: "offer", sdp: state.offer });
          const signal = await localSignal(peer, await peer.createAnswer(), lifetime.signal);
          if (lifetime.signal.aborted) return;
          await api(roomPath + "/answer", "PUT", signal);
          published = true;
        }
        if (peer && sender && state.answer && !answered) {
          await peer.setRemoteDescription({ type: "answer", sdp: state.answer });
          answered = true;
        }
        if (!lifetime.signal.aborted) timer = setTimeout(poll, 2_000);
      } catch (error) { fail(error); }
    }
    const videoTrack = capture.current?.getVideoTracks()[0];
    const ended = () => fail(new Error("Screen sharing ended."));
    const leave = () => {
      void fetch("/api" + roomPath, { method: "DELETE", keepalive: true }).catch(() => {});
      stop();
      setRoom(null); setStream(null); setStatus("");
    };
    videoTrack?.addEventListener("ended", ended);
    window.addEventListener("pagehide", leave);
    if (videoTrack?.readyState === "ended") ended();
    else void poll();
    return () => {
      window.removeEventListener("pagehide", leave);
      videoTrack?.removeEventListener("ended", ended);
      stop();
    };
  }, [roomPath, api, sender]);

  async function run(work) {
    setBusy(true); setError("");
    try { await work(); }
    catch (failure) { setError(failure.message); }
    finally { setBusy(false); }
  }

  async function start() {
    if (!navigator.mediaDevices?.getDisplayMedia) throw new Error("Screen sharing requires a supported browser and HTTPS or loopback.");
    const display = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: true });
    try {
      let deviceId = localStorage.getItem("guidebot.broadcastDevice");
      if (!deviceId) {
        deviceId = crypto.randomUUID();
        localStorage.setItem("guidebot.broadcastDevice", deviceId);
      }
      const pending = await api("/broadcast/sender/wait", "POST", { deviceId });
      capture.current = display;
      setStream(display);
      setStatus("Waiting for Receiver approval…");
      setRoom(pending);
    } catch (error) {
      display.getTracks().forEach(track => track.stop());
      throw error;
    }
  }

  function stop() {
    setRoom(null); setStream(null); setStatus("");
    return roomPath && api(roomPath, "DELETE");
  }

  return <main className="broadcast">
    <div className="theme-toolbar"><a href="/">Guide Bot administration</a><ThemeSwitch /></div>
    <section className="panel">
      <h1>Guide Bot {title}</h1>
      {error && <p role="alert" className="error">{error}</p>}
      {loading ? <p role="status">Checking your sign-in…</p> : !account ? <form onSubmit={event => {
        event.preventDefault();
        const fields = Object.fromEntries(new FormData(event.currentTarget));
        void run(async () => setAccount(await api("/login?portal=broadcast", "POST", fields)));
      }}>
        <p className="muted">Sign in with your business Viewer account.</p>
        <Field label="Email address" name="email" type="email" autoComplete="username" />
        <Field label="Password" name="password" type="password" autoComplete="current-password" />
        <button disabled={busy}>{busy ? "Signing in…" : "Sign in"}</button>
      </form> : <>
        <p>{account.email}</p>
        {sender ? <>
          <p>Your permanent Viewer ID</p>
          <code className="viewer-id">{account.viewerId}</code>
          {!room && <p><button disabled={busy || !account.viewerId} onClick={() => void run(start)}>Choose screen and wait for approval</button></p>}
        </> : !room && <form onSubmit={event => {
          event.preventDefault();
          const viewerId = new FormData(event.currentTarget).get("viewerId").toUpperCase();
          void run(async () => {
            setRoom(await api("/broadcast/receiver/approve", "POST", { viewerId }));
            setStatus("Approved. Connecting…");
          });
        }}>
          <Field label="Sender’s Viewer ID" name="viewerId" placeholder="VW-XXXXXXXX" pattern="[Vv][Ww]-[A-Fa-f0-9]{8}" maxLength={11} />
          <button disabled={busy}>Approve connection</button>
        </form>}
        {status && <p role="status" className="status">{status}</p>}
        {stream && <video ref={video} autoPlay playsInline muted={sender} controls={!sender} />}
        <p>{room && <button className="secondary" disabled={busy} onClick={() => void run(stop)}>Disconnect</button>}{" "}
          <button className="secondary" disabled={busy} onClick={() => void run(async () => {
            try { await api("/logout", "POST"); }
            finally { setRoom(null); setStream(null); setStatus(""); setAccount(null); }
          })}>Sign out</button></p>
      </>}
    </section>
  </main>;
}
