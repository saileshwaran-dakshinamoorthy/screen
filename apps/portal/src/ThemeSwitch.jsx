import React, { useEffect, useState } from "react";

const preference = "guidebot.theme";
const systemTheme = window.matchMedia("(prefers-color-scheme: dark)");
let savedTheme;
try { savedTheme = localStorage.getItem(preference); } catch { /* Storage can be unavailable. */ }
const initialTheme = savedTheme === "dark" || savedTheme === "light" ? savedTheme : systemTheme.matches ? "dark" : "light";
const root = document.documentElement;
root.dataset.theme = initialTheme;

export function ThemeSwitch() {
  const [dark, setDark] = useState(() => root.dataset.theme === "dark");

  useEffect(() => {
    function followSystem(event) {
      if (savedTheme === "light" || savedTheme === "dark") return;
      root.dataset.theme = event.matches ? "dark" : "light";
      setDark(event.matches);
    }
    systemTheme.addEventListener("change", followSystem);
    return () => systemTheme.removeEventListener("change", followSystem);
  }, []);

  function toggle() {
    savedTheme = dark ? "light" : "dark";
    root.dataset.theme = savedTheme;
    setDark(!dark);
    try { localStorage.setItem(preference, savedTheme); } catch { /* Keep the choice for this page. */ }
  }

  return <button className="theme-switch" type="button" onClick={toggle} aria-pressed={dark} aria-label="Dark theme">
    <span aria-hidden="true">{dark ? "☾" : "☀"}</span> {dark ? "Dark" : "Light"}
  </button>;
}
