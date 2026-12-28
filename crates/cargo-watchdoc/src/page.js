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
  notice.setAttribute("role", "status");
  notice.textContent = "The last build failed, so this page can be out of date. The terminal shows the error.";
  // With the colors of rustdoc's theme, which a page without docs does not have.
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

  // Asks in short requests, because a browser opens only six connections to a server: if every tab
  // kept one open, the next tab could not load.
  const followStatus = async () => {
    try {
      const response = await fetch("/_watchdoc/status");
      const status = await response.json();
      if (status.revision !== revision) {
        location.reload();
        return;
      }
      notice.hidden = !status.hasFailed;
    } catch {
      // The server is not running, but it may start again.
    }
    setTimeout(followStatus, 500);
  };
  addEventListener("DOMContentLoaded", () => {
    document.body.append(notice);
    followStatus();
  });
})();
