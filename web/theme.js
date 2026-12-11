"use strict";

// Light or dark override for this site. With nothing stored the page follows the system.
// The inline script in <head> applies the stored value before first paint; this file
// handles the toggle. The <meta name="color-scheme"> is the single source of truth:
// app.css maps its content to the color-scheme property.
(() => {
  const KEY = "color-scheme";
  const meta = document.querySelector('meta[name="color-scheme"]');
  const system = matchMedia("(prefers-color-scheme: dark)");
  const themeColors = [...document.querySelectorAll('meta[name="theme-color"]')];
  for (const m of themeColors) m.dataset.content = m.content;

  function stored() {
    try {
      const v = localStorage.getItem(KEY);
      return v === "light" || v === "dark" ? v : null;
    } catch {
      return null;
    }
  }

  const systemScheme = () => (system.matches ? "dark" : "light");
  const rendered = () => (meta.content === "light" || meta.content === "dark" ? meta.content : systemScheme());

  function announce() {
    // The browser toolbar color follows the page, not the system, while an override is set.
    const override = meta.content !== "light dark";
    const paper = getComputedStyle(document.documentElement).backgroundColor;
    for (const m of themeColors) m.content = override ? paper : m.dataset.content;
    document.dispatchEvent(new Event("colorschemechange"));
  }

  function apply(value) {
    meta.content = value ?? "light dark";
    announce();
  }

  document.getElementById("theme-toggle").addEventListener("click", () => {
    const target = rendered() === "dark" ? "light" : "dark";
    // Going back to what the system shows means following the system again,
    // so a later change of the system preference is not blocked by a stale choice.
    const value = target === systemScheme() ? null : target;
    try {
      if (value) localStorage.setItem(KEY, value);
      else localStorage.removeItem(KEY);
    } catch {
      // Site data blocked: the choice still applies to this page.
    }
    apply(value);
  });

  // Another tab changed the choice.
  addEventListener("storage", (e) => {
    if (e.key === KEY || e.key === null) apply(stored());
  });
  system.addEventListener("change", announce);
  if (meta.content !== "light dark") announce();
})();
