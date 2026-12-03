(function () {
  var C = window.__FARO__ || {};
  var F = window.GrafanaFaroWebSdk;
  // Same-origin and not deferred, so this only fails if a blocker ate it.
  // Telemetry must never be the reason a page breaks.
  if (!F) return;

  F.initializeFaro({
    url: C.url || "https://faro.opendiy.vn/collect",
    app: { name: C.app || "unknown", version: C.version || "0", environment: "production" },

    // Not decorative. Without a session, errors arrive with nothing tying
    // them to the visit they came from, and the replay instrumentation --
    // if this app ever gains one -- silently never starts.
    sessionTracking: { enabled: true, samplingRate: 1 },

    // Off by default in the SDK, which costs 4.6x on the wire. Measured on
    // the portal's landing page: 307KB raw over 43 seconds against 66KB
    // gzipped. Uses the browser's own CompressionStream, so no worker and
    // no extra bundle. Sentry compresses by default; Faro makes you ask.
    requestCompression: true,

    // No replay here. It belongs on webcaldav, where almost all behaviour is
    // in the browser; these two are mostly server-rendered pages where an
    // exception and a stack trace say the same thing a recording would.
    instrumentations: F.getWebInstrumentations({ captureConsole: false }),
  });
})();
