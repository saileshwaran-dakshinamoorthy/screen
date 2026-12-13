import React, { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { Broadcast } from "./Broadcast.jsx";
import { ThemeSwitch } from "./ThemeSwitch.jsx";
import "./style.css";

async function api(path, method = "GET", body) {
  const response = await fetch("/api" + path, {
    method, credentials: "same-origin", signal: AbortSignal.timeout(8_000),
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined
  });
  let data = null;
  if (response.status !== 204) {
    try { data = await response.json(); }
    catch { throw new Error("Guide Bot API is unavailable. Check that the backend is running."); }
  }
  if (!response.ok) throw Object.assign(new Error(data?.error || "Request failed"), { status: response.status, field: data?.field });
  return data;
}

function Field({ label, ...properties }) {
  return <label>{label}<input required {...properties} /></label>;
}
const values = event => Object.fromEntries(new FormData(event.currentTarget));
const validDate = value => Boolean(value) && Number.isFinite(new Date(value).getTime());
const date = value => validDate(value) ? new Date(value).toLocaleString() : "Not set";
const limitValues = form => ({ viewers: Number(form.viewers), devices: Number(form.devices), sessions: Number(form.sessions) });

function useApiData(path, revision) {
  const [data, setData] = useState(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!path) return;
    let active = true;
    setData(null); setError("");
    api(path).then(result => { if (active) setData(result); })
      .catch(failure => { if (active) setError(failure.message); });
    return () => { active = false; };
  }, [path, revision]);
  return { data, error };
}

function App() {
  const [user, setUser] = useState(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    api("/me").then(account => {
      if (account.role !== "viewer") setUser(account);
    }).catch(failure => {
      if (failure.status !== 401) setError(failure.message);
    }).finally(() => setLoading(false));
  }, []);
  async function action(work, onError) {
    setBusy(true); setError("");
    try { await work(); setRevision(value => value + 1); }
    catch (failure) {
      if (failure.status === 401 && user) setUser(null);
      if (onError && failure.status !== 401) onError(failure);
      else setError(failure.message);
    }
    finally { setBusy(false); }
  }
  if (loading) return <main className="login"><p>Loading Guide Bot…</p></main>;
  if (!user) return <main className="login">
    <div className="theme-toolbar"><div className="brand"><span className="brandmark">G</span>Guide Bot</div><ThemeSwitch /></div>
    <h1>Your team.<br/>Connected.</h1>
    <p className="muted">Sign in to your business workspace.</p>
    <form onSubmit={event => { event.preventDefault(); const body = values(event); action(async () => setUser(await api("/login?portal=admin", "POST", body))); }}>
      <Field label="Email address" name="email" type="email" autoComplete="username" />
      <Field label="Password" name="password" type="password" autoComplete="current-password" />
      {error && <p role="alert" className="error">{error}</p>}
      <button disabled={busy}>{busy ? "Signing in…" : "Sign in"}</button>
    </form>
    <a href={`guidebot-viewer://connect?origin=${encodeURIComponent(window.location.origin)}`}>Open Guide Bot Viewer</a>
    <p><a href="/?broadcast=sender">Open Sender</a> · <a href="/?broadcast=receiver">Open Receiver</a></p>
  </main>;
  const role = user.role === "super_admin" ? "Super Admin" : "Business Admin";
  return <div className="shell workspace">
    <aside>
      <div className="brand"><span className="brandmark">G</span>Guide Bot</div>
      <nav aria-label="Workspace"><span className="nav-label">Workspace</span><div className="nav-item" aria-current="page"><span aria-hidden="true">▦</span>{user.role === "super_admin" ? "Businesses" : "Team workspace"}</div></nav>
      <div className="profile"><div className="profile-identity"><span className="avatar" aria-hidden="true">{user.name?.slice(0, 1).toUpperCase() || "G"}</span><div><strong>{user.name}</strong><small>{role}</small></div></div>
        <button className="secondary" disabled={busy} onClick={() => action(async () => { await api("/logout", "POST"); setUser(null); })}>Sign out</button>
      </div>
    </aside>
    <main className="workspace-main">
      <div className="workspace-bar"><span>Administration</span><span className="workspace-divider">/</span><strong>{user.role === "super_admin" ? "Businesses" : "Team workspace"}</strong><ThemeSwitch /></div>
      {error && <p role="alert" className="error">{error}</p>}
      {user.role === "super_admin" && <Businesses {...{ action, busy, revision }} />}
      {user.role === "business_admin" && <Team {...{ action, busy, revision }} />}
    </main>
  </div>;
}

const businessName = item => item.name?.trim() || "Unnamed business";
const configured = item => validDate(item.expiresAt) && ["viewers", "devices", "sessions"].every(key => Number.isInteger(item.limits?.[key]));
const businessStatus = item => item.licenseStatus ?? (!configured(item) ? "Needs setup" : item.enabled === false ? "Disabled" :
  new Date(item.expiresAt) <= new Date() ? "Expired" : "Active");
const expiryDate = value => validDate(value) ? new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(value)) : "Not set";
const usage = (used, limit) => Number.isInteger(limit) ? `${used ?? 0} / ${limit}` : "—";

function Drawer({ title, close, children }) {
  const dialog = useRef(null);
  useEffect(() => {
    const element = dialog.current;
    element.showModal();
    return () => element.close();
  }, []);
  return <dialog className="drawer" ref={dialog} aria-labelledby="drawer-title" onCancel={event => {
    event.preventDefault(); close();
  }}>
    <div className="drawer-heading"><h2 id="drawer-title">{title}</h2><button type="button" className="icon-button" aria-label="Close panel" onClick={close}>×</button></div>
    <div className="drawer-content">{children}</div>
  </dialog>;
}

function SubscriptionFields({ item }) {
  return <>
    <div className="field-row">
      <Field label="Viewers" name="viewers" type="number" min="1" max="10000" defaultValue={item?.limits?.viewers ?? 5} />
      <Field label="Devices" name="devices" type="number" min="1" max="10000" defaultValue={item?.limits?.devices ?? 10} />
      <Field label="Sessions" name="sessions" type="number" min="1" max="1000" defaultValue={item?.limits?.sessions ?? 2} />
    </div>
    <Field label="License expiry (UTC)" name="expiresAt" type="date" defaultValue={validDate(item?.expiresAt) ? new Date(item.expiresAt).toISOString().slice(0, 10) : undefined} />
  </>;
}

function Businesses({ action, busy, revision }) {
  const { data, error } = useApiData("/businesses", revision);
  const businesses = Array.isArray(data) ? data : [];
  const [license, setLicense] = useState("");
  const [notice, setNotice] = useState("");
  const [panel, setPanel] = useState(null);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("All statuses");
  const [page, setPage] = useState(0);
  const [formError, setFormError] = useState(null);
  const matching = businesses.filter(item => {
    const search = query.trim().toLowerCase();
    return (filter === "All statuses" || businessStatus(item) === filter) &&
      (businessName(item).toLowerCase().includes(search) || (item.publicId || item.id).toLowerCase().includes(search));
  });
  const pageSize = 10;
  const lastPage = Math.max(0, Math.ceil(matching.length / pageSize) - 1);
  const displayed = Math.min(page, lastPage);
  const start = displayed * pageSize;
  const selection = matching.slice(start, start + pageSize);
  const close = () => { if (!busy) setPanel(null); };
  const open = (kind, item) => { setFormError(null); setPanel({ kind, item }); };

  function submit(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const fields = values(event);
    const expiresAt = new Date(fields.expiresAt + "T23:59:59Z");
    setFormError(null);
    if (!validDate(expiresAt) || expiresAt <= new Date()) {
      setFormError({ message: "Enter a license expiry date in the future." });
      return;
    }
    const subscription = { limits: limitValues(fields), expiresAt: expiresAt.toISOString() };
    const creating = panel.kind === "create";
    void action(async () => {
      if (creating) {
        const result = await api("/businesses", "POST", {
          ...subscription, name: fields.business,
          admin: { name: fields.name, email: fields.email.trim(), password: fields.password }
        });
        setLicense(result.license);
        setNotice("");
        setQuery(""); setFilter("All statuses"); setPage(0);
      } else {
        await api("/businesses/" + panel.item.id, "PATCH", { ...subscription, enabled: fields.enabled === "on" });
        setNotice("Subscription updated.");
      }
      setPanel(null);
    }, failure => {
      setFormError(failure);
      if (failure.field === "email") form.elements.namedItem("email")?.focus();
    });
  }

  const metrics = [
    ["Businesses", businesses.length],
    ["Active licenses", businesses.filter(item => businessStatus(item) === "Active").length],
    ["Viewer accounts", businesses.reduce((total, item) => total + (item.viewerCount ?? 0), 0)],
    ["Live sessions", businesses.reduce((total, item) => total + (item.activeSessions ?? 0), 0)]
  ];
  return <>
    <header className="page-heading"><div><h1>Businesses</h1><p className="muted">Manage business accounts, subscriptions, and access.</p></div>
      <button type="button" className="primary" onClick={() => open("create")}><span aria-hidden="true">＋</span> Add business</button>
    </header>
    <div className="overview-metrics">{metrics.map(([label, value]) => <article key={label}><small>{label}</small><strong>{data ? value : "—"}</strong></article>)}</div>
    {license && <section className="license" role="status"><strong>Business created. Save this license securely.</strong><code>{license}</code><button className="secondary" onClick={() => setLicense("")}>Dismiss license</button></section>}
    {notice && <p role="status" className="status">{notice}</p>}
    <section className="business-directory">
      <div className="directory-toolbar">
        <div><h2>Business directory</h2><p>{data ? `${businesses.length} ${businesses.length === 1 ? "business" : "businesses"}` : "Business accounts"}</p></div>
        <div className="directory-controls">
          <input type="search" aria-label="Search businesses" placeholder="Search businesses…" value={query} onChange={event => { setQuery(event.target.value); setPage(0); }} />
          <select aria-label="Filter by license status" value={filter} onChange={event => { setFilter(event.target.value); setPage(0); }}>
            {["All statuses", "Active", "Disabled", "Expired", "Needs setup"].map(status => <option key={status}>{status}</option>)}
          </select>
        </div>
      </div>
      {error ? <p role="alert" className="error">{error}</p> : !data ? <p role="status" className="empty">Loading businesses…</p> : !selection.length ?
        <p className="empty">{businesses.length ? "No businesses match your search or filter." : "Add a business to create its admin account and issue a license."}</p> :
        <div className="table-scroll"><table>
          <thead><tr><th scope="col">Business</th><th scope="col">License</th><th scope="col">Viewers</th><th scope="col">Devices</th><th scope="col">Sessions</th><th scope="col">Expires (UTC)</th><th scope="col"><span className="visually-hidden">Actions</span></th></tr></thead>
          <tbody>{selection.map(item => {
            const name = businessName(item);
            const status = businessStatus(item);
            return <tr key={item.id}>
              <td><div className="business-name"><span className="business-avatar" aria-hidden="true">{name.slice(0, 2).toUpperCase()}</span><strong>{name}</strong></div></td>
              <td><span className={status === "Active" ? "license-badge active" : "license-badge"}>{status}</span></td>
              <td>{usage(item.viewerCount, item.limits?.viewers)}</td><td>{usage(item.devices?.length, item.limits?.devices)}</td><td>{usage(item.activeSessions, item.limits?.sessions)}</td>
              <td>{expiryDate(item.expiresAt)}</td><td><button className="secondary" type="button" aria-label={`Open ${name}`} onClick={() => open("details", item)}>Open</button></td>
            </tr>;
          })}</tbody>
        </table></div>}
      {data && matching.length > 0 && <footer className="directory-footer">
        <span>Showing {start + 1}–{start + selection.length} of {matching.length}</span>
        <div><button className="secondary" aria-label="Previous page" disabled={displayed === 0} onClick={() => setPage(displayed - 1)}>Previous</button>
        <button className="secondary" aria-label="Next page" disabled={displayed === lastPage} onClick={() => setPage(displayed + 1)}>Next</button></div>
      </footer>}
    </section>
    {panel && <Drawer title={panel.kind === "create" ? "Add business" : businessName(panel.item)} close={close}>
      {panel.kind === "details" ? <>
        {formError && <p role="alert" className="error">{formError.message}</p>}
        {!panel.item.readOnly && configured(panel.item) && <button className="secondary" type="button" onClick={() => open("edit", panel.item)}>Edit subscription</button>}
        <BusinessDetails key={panel.item.id} selected={panel.item.id} {...{ busy, revision }}
          action={work => action(async () => { setFormError(null); await work(); }, setFormError)} />
      </> : <form onSubmit={submit}>
        {panel.kind === "create" && <>
          <Field label="Business name" name="business" maxLength={100} autoFocus />
          <fieldset><legend>Business Admin</legend>
            <Field label="Full name" name="name" maxLength={100} autoComplete="name" />
            <Field label="Email address" name="email" type="email" maxLength={254} autoComplete="email"
              aria-invalid={formError?.field === "email" ? true : undefined}
              aria-describedby={formError?.field === "email" ? "business-email-error" : undefined}
              onChange={() => { if (formError?.field === "email") setFormError(null); }} />
            {formError?.field === "email" && <p className="field-error" id="business-email-error" role="alert">{formError.message}</p>}
            <Field label="Initial password" name="password" type="password" minLength={12} maxLength={128} autoComplete="new-password" />
            <p className="field-hint">Use at least 12 characters.</p>
          </fieldset>
        </>}
        <fieldset><legend>Subscription</legend><SubscriptionFields item={panel.item} />
          {panel.kind === "edit" && <label className="checkbox-label"><input name="enabled" type="checkbox" defaultChecked={panel.item.enabled} /> Business enabled</label>}
        </fieldset>
        {formError && formError.field !== "email" && <p role="alert" className="error">{formError.message}</p>}
        <div className="drawer-actions"><button type="button" className="secondary" disabled={busy} onClick={close}>Cancel</button>
          <button type="submit" className="primary" disabled={busy}>{busy ? "Saving…" : panel.kind === "create" ? "Create business" : "Save subscription"}</button>
        </div>
      </form>}
    </Drawer>}
  </>;
}

function BusinessDetails({ selected, action, busy, revision }) {
  const path = "/businesses/" + selected;
  const { data, error } = useApiData(path, revision);
  return <section className="business-details">
    {error ? <p role="alert" className="error">{error}</p> : !data ? <p role="status">Loading business details…</p> : <>
      <div className="detail-license"><strong>{businessStatus(data.business)}</strong><span>License expiry · {expiryDate(data.business.expiresAt)}</span></div>
      {data.business.planName && <p>Plan · {data.business.planName}</p>}
      {data.business.readOnly && <p className="muted">Manage this business in the Helper admin portal.</p>}
      {!configured(data.business) && <p className="muted">This record is missing subscription settings.</p>}
      <h3>Devices</h3>
      {data.business.devices.map(device => <p key={device.id}>{device.name} {!data.business.readOnly && <button className="secondary" disabled={busy} onClick={() => action(() => api(path + "/devices/" + device.id, "DELETE"))}>Revoke device</button>}</p>)}
      {!data.business.devices.length && <p className="empty">No devices registered.</p>}
      <h3>Sessions</h3>
      {data.sessions.map(session => <p key={session.id}>{session.status} · {date(session.expiresAt)} {!data.business.readOnly && <button className="secondary" disabled={busy} onClick={() => action(() => api(path + "/sessions/" + session.id, "DELETE"))}>Revoke session</button>}</p>)}
      {!data.sessions.length && <p className="empty">No active reservations.</p>}
      <h3>Recent audit events</h3>
      {data.audit.map(event => <p key={event.id}>{event.action} · {date(event.createdAt)}</p>)}
      {!data.audit.length && <p className="empty">No audit events recorded.</p>}
    </>}
  </section>;
}

function Team({ action, busy, revision }) {
  const { data: team, error } = useApiData("/team", revision);
  const [section, setSection] = useState("Viewers");
  const [query, setQuery] = useState("");
  const [panel, setPanel] = useState(null);
  const [formError, setFormError] = useState(null);
  const [notice, setNotice] = useState("");
  const open = (kind, member) => { setFormError(null); setPanel({ kind, member }); };
  const close = () => { if (!busy) setPanel(null); };
  const member = panel?.member;
  const search = query.trim().toLowerCase();
  const viewers = team?.users.filter(user =>
    [user.name, user.email, user.viewerId].some(value => value?.toLowerCase().includes(search))
  ) ?? [];

  function update(work, message) {
    void action(async () => { await work(); setNotice(message); });
  }

  function saveViewer(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const { name, email, password } = values(event);
    const body = { name, email: email.trim(), ...(password ? { password } : {}) };
    setFormError(null);
    void action(async () => {
      await api(member ? "/team/" + member.id : "/team", member ? "PATCH" : "POST", body);
      setNotice(member ? password ? "Viewer updated and signed out." : "Viewer updated." : "Viewer account created.");
      setPanel(null); setQuery(""); setSection("Viewers");
    }, failure => {
      setFormError(failure);
      if (failure.field === "email") form.elements.namedItem("email")?.focus();
    });
  }

  return <>
    <header className="page-heading team-heading">
      <div><h1>Team workspace</h1>{team && <p className="muted">{businessName(team.business)} · License expires {expiryDate(team.business.expiresAt)} (UTC)</p>}</div>
      <div className="team-actions">
        <button className="secondary" onClick={() => open("host")}>Open Host</button>
        <button className="primary" disabled={!team || busy} onClick={() => open("viewer")}><span aria-hidden="true">＋</span> Add Viewer</button>
      </div>
    </header>
    {notice && <p role="status" className="status">{notice}</p>}
    {error ? <p className="error" role="alert">{error}</p> : !team ? <p role="status" className="empty">Loading team…</p> : <>
      <div className="overview-metrics team-metrics">{[
        ["Viewer accounts", team.business.viewerCount, team.business.limits.viewers],
        ["Registered devices", team.business.devices.length, team.business.limits.devices],
        ["Reserved sessions", team.business.activeSessions, team.business.limits.sessions]
      ].map(([label, current, limit]) => <article key={label}>
        <small>{label}</small><strong>{current}<span> / {limit}</span></strong>
      </article>)}</div>
      <section className="business-directory team-directory" aria-labelledby="team-directory-heading">
        <div className="directory-toolbar">
          <div><h2 id="team-directory-heading">{section === "Viewers" ? "Viewer accounts" : section === "Devices" ? "Registered devices" : "Session reservations"}</h2></div>
          {section === "Viewers" && <div className="directory-controls">
            <input type="search" aria-label="Search Viewers" placeholder="Search name, email, or Viewer ID…" value={query} onChange={event => setQuery(event.target.value)} />
          </div>}
        </div>
        <nav className="team-sections" aria-label="Team records">
          {["Viewers", "Devices", "Sessions"].map(label => <button key={label} type="button" aria-pressed={section === label} onClick={() => setSection(label)}>{label}</button>)}
        </nav>
        {section === "Viewers" && (viewers.length ? <div className="table-scroll"><table>
          <thead><tr><th scope="col">Team member</th><th scope="col">Viewer ID</th><th scope="col">Access</th><th scope="col">Actions</th></tr></thead>
          <tbody>{viewers.map(user => <tr key={user.id}>
            <td><div className="business-name"><span className="business-avatar" aria-hidden="true">{user.name?.slice(0, 2).toUpperCase() || "VW"}</span><div><strong>{user.name}</strong><small>{user.email}</small></div></div></td>
            <td><code>{user.viewerId || "—"}</code></td><td><span className={user.enabled ? "license-badge active" : "license-badge"}>{user.enabled ? "Active" : "Disabled"}</span></td>
            <td><div className="team-actions">
              <button className="secondary" disabled={busy} onClick={() => open("viewer", user)}>Edit</button>
              <button className="secondary" disabled={busy} onClick={() => update(
                () => api("/team/" + user.id, "PATCH", { enabled: !user.enabled }),
                user.enabled ? "Viewer disabled." : "Viewer enabled."
              )}>{user.enabled ? "Disable" : "Enable"}</button>
            </div></td>
          </tr>)}</tbody>
        </table></div> : <div className="empty team-empty">
          <strong>{team.users.length ? "No matching Viewers" : "No Viewer accounts yet"}</strong>
          <p>{team.users.length ? "Try another name, email, or Viewer ID." : "Add a Viewer account to give a team member access to Guide Bot."}</p>
        </div>)}
        {section === "Devices" && (team.business.devices.length ? <div className="table-scroll"><table>
          <thead><tr><th scope="col">Device</th><th scope="col">Actions</th></tr></thead>
          <tbody>{team.business.devices.map(device => <tr key={device.id}><td>{device.name}</td><td>
            <button className="secondary" disabled={busy} onClick={() => update(() => api("/devices/" + device.id, "DELETE"), "Device removed and its requests revoked.")}>Remove device</button>
          </td></tr>)}</tbody>
        </table></div> : <p className="empty">No registered devices.</p>)}
        {section === "Sessions" && (team.sessions.length ? <div className="table-scroll"><table>
          <thead><tr><th scope="col">Viewer</th><th scope="col">Status</th><th scope="col">Expires</th><th scope="col">Actions</th></tr></thead>
          <tbody>{team.sessions.map(session => <tr key={session.id}>
            <td>{team.users.find(user => user.id === session.viewer)?.viewerId || "Viewer"}</td><td>{session.status}</td><td>{date(session.expiresAt)}</td>
            <td><button className="secondary" disabled={busy} onClick={() => update(() => api("/sessions/" + session.id, "DELETE"), "Session revoked.")}>Revoke session</button></td>
          </tr>)}</tbody>
        </table></div> : <p className="empty">No active reservations.</p>)}
      </section>
    </>}
    {panel && <Drawer title={panel.kind === "host" ? "Connect from the host" : member ? "Edit Viewer" : "Add Viewer"} close={close}>
      {panel.kind === "host" ? <Connection busy={busy} /> : <form onSubmit={saveViewer}>
        {member?.viewerId && <p className="field-hint">Viewer ID · {member.viewerId}</p>}
        <Field label="Full name" name="name" maxLength={100} defaultValue={member?.name} autoFocus />
        <Field label="Email address" name="email" type="email" maxLength={254} defaultValue={member?.email} autoComplete="email"
          aria-invalid={formError?.field === "email" ? true : undefined}
          aria-describedby={formError?.field === "email" ? "viewer-email-error" : undefined}
          onChange={() => { if (formError?.field === "email") setFormError(null); }} />
        {formError?.field === "email" && <p className="field-error" role="alert" id="viewer-email-error">{formError.message}</p>}
        <Field label={member ? "New password (optional)" : "Initial password"} name="password" type="password"
          autoComplete="new-password" minLength={12} maxLength={128} required={!member} />
        <p className="field-hint">{member ? "Leave blank to keep the current password. A reset signs the Viewer out." : "Use at least 12 characters."}</p>
        {formError && formError.field !== "email" && <p role="alert" className="error">{formError.message}</p>}
        <div className="drawer-actions"><button type="button" className="secondary" disabled={busy} onClick={close}>Cancel</button>
          <button className="primary" disabled={busy}>{busy ? "Saving…" : member ? "Save Viewer" : "Create Viewer"}</button></div>
      </form>}
    </Drawer>}
  </>;
}

function Connection({ busy }) {
  const [status, setStatus] = useState("");
  function launch(event) {
    event.preventDefault();
    const viewerId = encodeURIComponent(values(event).viewerId);
    const origin = encodeURIComponent(window.location.origin);
    window.location.assign(`guidebot-host://connect?origin=${origin}&viewerId=${viewerId}`);
    setStatus("Continue in Guide Bot Host.");
  }
  return <>
    <p className="muted">Enter your team’s waiting Viewer ID. You’ll approve screen sharing in the Windows Host app.</p>
    <form onSubmit={launch}>
      <Field label="Waiting Viewer ID" name="viewerId" placeholder="VW-XXXXXXXX" pattern="VW-[A-F0-9]{8}" maxLength={11} onInput={event => { event.currentTarget.value = event.currentTarget.value.toUpperCase(); }} />
      <button className="primary" disabled={busy}>Open Guide Bot Host</button>
    </form>
    <p className="field-hint">Guide Bot must be installed on this PC.</p>
    {status && <p role="status" className="status">{status}</p>}
  </>;
}

const mode = new URLSearchParams(window.location.search).get("broadcast");
createRoot(document.getElementById("root")).render(
  mode === "sender" || mode === "receiver" ? <Broadcast {...{ mode, api, Field }} /> : <App />
);
