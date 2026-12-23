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

  // Asks in short requests, because a browser opens only six connections to a server: if every tab
  // kept one open, the next tab could not load.
  const reloadWhenOutdated = async () => {
    try {
      const response = await fetch("/_watchdoc/revision");
      if (response.ok && (await response.text()) !== revision) {
        location.reload();
        return;
      }
    } catch {
      // The server is not running, but it may start again.
    }
    setTimeout(reloadWhenOutdated, 500);
  };
  reloadWhenOutdated();
})();
