(function () {
  var C = window.__FARO__ || {};
  var F = window.GrafanaFaroWebSdk;
  // Same-origin and not deferred, so this only fails if a blocker ate it.
  // Telemetry must never be the reason a page breaks.
  if (!F) return;

  var faro = F.initializeFaro({
    url: C.url || "https://faro.opendiy.vn/collect",
    app: { name: C.app || "unknown", version: C.version || "0", environment: "production" },

    // Not decorative. Without a session, errors arrive with nothing tying
    // them to the visit they came from, and the replay instrumentation --
    // if this app ever gains one -- silently never starts.
    sessionTracking: { enabled: true, samplingRate: 1 },

    // Off, and not by oversight.
    //
    // Turning it on makes the SDK send `Content-Encoding: gzip`, and Alloy's
    // faro.receiver does not decompress a request body -- it reads the gzip
    // bytes as JSON and refuses them. Grafana Cloud's collector handles it;
    // the OSS receiver does not. Measured end to end: with it on, every
    // payload from every app was dropped and the only evidence anywhere was
    // "Delivery retries exhausted" in a console nobody watches.
    //
    // The cost of leaving it off is 4.6x on the wire -- 307KB raw against
    // 66KB gzipped over the same 43 seconds. That is the price of the
    // receiver we actually run, and losing 100% of the data is worse.
    requestCompression: false,

    // No replay here. It belongs on webcaldav, where almost all behaviour is
    // in the browser; these two are mostly server-rendered pages where an
    // exception and a stack trace say the same thing a recording would.
    instrumentations: F.getWebInstrumentations({ captureConsole: false }),
  });

  // Strip the query string off every signal's page URL.
  //
  // `sanitizeMetaHref` on the replay instrumentation covers the href inside
  // an rrweb Meta event and nothing else. `meta.page.url` is attached by the
  // SDK to every log line, exception, measurement and event, and it carries
  // the query string verbatim.
  //
  // That is not hypothetical: webcaldav's connect form puts the CalDAV
  // account name in `?server=...&username=...`, and five lines carrying a
  // real account name were found in Loki before this existed. The server
  // side already logs `uri().path()` for the same reason; this is the half
  // that was missed.
  //
  // A beforeSend hook rather than per-instrumentation options, because it
  // sees every item whichever instrumentation produced it -- including ones
  // added later.
  faro.transports.addBeforeSendHooks(function (item) {
    var url = item && item.meta && item.meta.page && item.meta.page.url;
    if (typeof url === "string") {
      var cut = url.indexOf("?");
      if (cut !== -1) item.meta.page.url = url.slice(0, cut);
    }
    return item;
  });

})();
