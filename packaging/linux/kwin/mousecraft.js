// Reports the active window to the mousecraft daemon over the session bus.
// Loaded at runtime by mousecraftd through org.kde.KWin.Scripting.

function reportWindow(window) {
    if (!window) {
        return;
    }

    var resourceClass = "";
    var caption = "";
    var pid = 0;
    try { resourceClass = window.resourceClass || ""; } catch (e) {}
    try { caption = window.caption || ""; } catch (e) {}
    try { pid = window.pid || 0; } catch (e) {}
    if (!pid) {
        try { pid = window.processId || 0; } catch (e) {}
    }

    callDBus(
        "io.github.oxakromax.Mousecraft",
        "/io/github/oxakromax/Mousecraft",
        "io.github.oxakromax.Mousecraft",
        "WindowActivated",
        String(resourceClass),
        String(caption),
        Number(pid)
    );
}

workspace.windowActivated.connect(reportWindow);
reportWindow(workspace.activeWindow);
