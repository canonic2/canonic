// Testrun's Linux Firefox native capture correction. Applied to the pinned
// Juggler TargetRegistry.js (Mozilla Public License 2.0) before tree sealing.
// https://www.mozilla.org/MPL/2.0/
    // The native service clips a physical client surface, whereas viewport and
    // rect are CSS pixels. Remove decorations before converting the origin.
    const clientOrigin = this._window.mozInnerScreenY - this._window.screenY;
    const captureWidth = Math.round(viewport.width * devicePixelRatio);
    const captureHeight = Math.round(viewport.height * devicePixelRatio);
    const captureTop = devicePixelRatio * (rect.top - clientOrigin);
    if (![devicePixelRatio, captureWidth, captureHeight, captureTop].every(Number.isFinite) ||
        devicePixelRatio <= 0 || captureWidth < 0 || captureHeight < 0 || captureTop < 0)
      throw new Error('Native screencast geometry is unavailable');
    this._screencastId = screencastService.startScreencast(screencastClient, docShell, width, height, quality || 90, captureWidth, captureHeight, captureTop);
