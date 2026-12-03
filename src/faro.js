(function(){
  var C=window.__FARO__||{},
      URL_=C.url||"https://faro.opendiy.vn/collect",
      APP_=C.app||"unknown",
      VER_=C.version||"0";
  // One id per tab, so several errors from one visit group together. Not
  // persisted: nothing here should outlive the tab or identify a person.
  var sid=Math.random().toString(36).slice(2)+Date.now().toString(36);

  // The query string never leaves the browser. webcaldav's /connect carries
  // ?server=...&username=..., and the username is a CalDAV account name --
  // the same reason the server-side access log records `path` and not the
  // whole URI.
  function page(){ var l=location; return l.origin+l.pathname; }

  function meta(){
    return {
      app:{name:APP_,version:VER_,environment:"production"},
      session:{id:sid},
      page:{url:page()},
      browser:{name:navigator.userAgent,mobile:!!navigator.userAgentData&&!!navigator.userAgentData.mobile}
    };
  }

  function send(body){
    body.meta=meta();
    var s=JSON.stringify(body);
    // fetch first, sendBeacon second -- the opposite of the usual advice,
    // and measured rather than assumed. A privacy extension blocks the
    // beacon at the network layer while `navigator.sendBeacon` still
    // returns true, so a beacon-first client reports success and sends
    // nothing. The same extension let the identical fetch through.
    //
    // `keepalive` is what makes fetch survive the page going away, which is
    // the only thing the beacon was buying.
    try{
      fetch(URL_,{method:"POST",body:s,headers:{"Content-Type":"application/json"},
                  keepalive:true,mode:"cors"})
        .catch(beacon);
      return;
    }catch(e){ beacon(); }
    function beacon(){
      if(!navigator.sendBeacon) return;
      try{ navigator.sendBeacon(URL_,new Blob([s],{type:"application/json"})); }catch(e){}
    }
  }

  function now(){ return new Date().toISOString(); }

  function frames(stack){
    if(!stack) return [];
    return String(stack).split("\n").slice(0,30).map(function(l){ return {function:l.trim()}; });
  }

  function exception(type,value,stack){
    send({exceptions:[{type:type||"Error",value:String(value||"").slice(0,2000),
      stacktrace:{frames:frames(stack)},timestamp:now()}]});
  }

  window.addEventListener("error",function(e){
    // Resource errors (a failed <img>/<script>) have no `error` and a
    // different shape; reported as their own type so they do not look like
    // thrown exceptions.
    if(e.error) exception(e.error.name,e.error.message,e.error.stack);
    else if(e.target&&e.target.tagName) exception("ResourceError",e.target.tagName+" failed to load",null);
    else exception("Error",e.message,null);
  },true);

  window.addEventListener("unhandledrejection",function(e){
    var r=e.reason;
    exception("UnhandledRejection",(r&&r.message)||r,(r&&r.stack)||null);
  });

  // Core Web Vitals from the platform's own observers rather than a library.
  // Reported once on the way out: LCP and CLS are only final when the page
  // is, and sending each update would be noise.
  var vitals={};
  function obs(type,fn){
    try{ new PerformanceObserver(function(l){ l.getEntries().forEach(fn); })
      .observe({type:type,buffered:true}); }catch(e){}
  }
  obs("largest-contentful-paint",function(e){ vitals.lcp=Math.round(e.startTime); });
  obs("layout-shift",function(e){ if(!e.hadRecentInput) vitals.cls=(vitals.cls||0)+e.value; });
  obs("first-input",function(e){ vitals.fid=Math.round(e.processingStart-e.startTime); });
  obs("event",function(e){ if(e.interactionId) vitals.inp=Math.max(vitals.inp||0,Math.round(e.duration)); });

  addEventListener("pagehide",function(){
    var nav=performance.getEntriesByType("navigation")[0];
    if(nav) vitals.ttfb=Math.round(nav.responseStart);
    if(vitals.cls!=null) vitals.cls=Math.round(vitals.cls*1000)/1000;
    if(Object.keys(vitals).length)
      send({measurements:[{type:"web-vitals",values:vitals,timestamp:now()}]});
  },{once:true});
})();
