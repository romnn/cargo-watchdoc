(() => {
  const { revision, light, dark } = document.currentScript.dataset;

  if (light) {
    // Leaves the theme stored in rustdoc's settings alone, because every project served at this
    // address shares them.
    const prefersDark = matchMedia("(prefers-color-scheme: dark)");
    const applyTheme = () => {
      document.documentElement.dataset.theme = prefersDark.matches ? dark : light;
    };
    applyTheme();
    prefersDark.addEventListener("change", applyTheme);
  }

  const notice = document.createElement("div");
  notice.hidden = true;
  notice.textContent = "The last build failed, so this page can be out of date. The terminal shows the error.";
  // The colors of rustdoc's theme, or those of the browser on a page that is not by rustdoc.
  notice.style.cssText = `
    position: fixed;
    right: 1rem;
    bottom: 1rem;
    max-width: calc(100vw - 2rem);
    box-sizing: border-box;
    padding: 0.5rem 1rem;
    border: 1px solid var(--warning-border-color, orange);
    border-radius: 4px;
    background: var(--main-background-color, canvas);
    color: var(--main-color, canvastext);
    z-index: 1000;
  `;
  // A screen reader only tells what changes inside an element that it already knows.
  const announcer = document.createElement("div");
  announcer.setAttribute("role", "status");
  announcer.append(notice);
  addEventListener("DOMContentLoaded", () => document.body.append(announcer));

  // Asks in short requests, because a browser opens only six connections to a server: if every tab
  // kept one open, the next tab could not load.
  const reloadWhenOutdated = async () => {
    try {
      const response = await fetch("/_watchdoc/revision");
      if (response.ok) {
        if ((await response.text()) !== revision) {
          location.reload();
          return;
        }
        notice.hidden = response.headers.get("x-last-build") !== "failed";
      }
    } catch {
      // The server is not running, but it may start again.
    }
    setTimeout(reloadWhenOutdated, 500);
  };
  reloadWhenOutdated();
})();
