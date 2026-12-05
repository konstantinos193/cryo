// The request firewall: a page script that tries to call a listed tracker
// gets a network-shaped failure instead. This is the defence the engine
// can enforce without resource interception — `fetch`, `XMLHttpRequest`,
// `sendBeacon` and `WebSocket`. Images and frames the HTML parser loads
// are not covered; `PRIVACY.md` says which half this is.
function installRequestFirewall(cfg) {
  var hosts = (cfg && cfg.trackers) || [];
  var listed = function (host) {
    for (var i = 0; i < hosts.length; i++) {
      var parent = hosts[i];
      if (host === parent) return true;
      if (host.length > parent.length &&
          host.slice(-(parent.length + 1)) === "." + parent) {
        return true;
      }
    }
    return false;
  };
  var blocked = function (input) {
    if (!input) return false;
    try {
      var url = new URL(String(input), location.href);
      if (
        url.protocol !== "http:" &&
        url.protocol !== "https:" &&
        url.protocol !== "ws:" &&
        url.protocol !== "wss:"
      ) {
        return false;
      }
      var host = url.hostname.toLowerCase().replace(/\.$/, "");
      // The site the reader chose is not a third party to itself.
      if (host === location.hostname.toLowerCase()) return false;
      return listed(host);
    } catch (e) {
      return false;
    }
  };
  var target = function (input) {
    if (!input) return null;
    if (typeof input === "string" || input instanceof URL) return input;
    return input.url || null;
  };

  var realFetch = window.fetch;
  if (realFetch) {
    window.fetch = function (input, init) {
      if (blocked(target(input))) {
        // What the platform itself returns for a blocked request: an
        // opaque network failure, not a policy exception a page can probe.
        return Promise.reject(new TypeError("Failed to fetch"));
      }
      return realFetch.apply(this, arguments);
    };
  }

  var xhrProto =
    typeof XMLHttpRequest !== "undefined" ? XMLHttpRequest.prototype : null;
  if (xhrProto && xhrProto.open && xhrProto.send) {
    var open = xhrProto.open;
    var send = xhrProto.send;
    xhrProto.open = function (method, url) {
      this.__cryo_blocked = blocked(url);
      if (this.__cryo_blocked) return;
      return open.apply(this, arguments);
    };
    xhrProto.send = function () {
      if (this.__cryo_blocked) {
        var request = this;
        setTimeout(function () {
          try {
            request.dispatchEvent(new Event("error"));
            request.dispatchEvent(new Event("loadend"));
          } catch (e) {
            // A listener that throws is the page's problem.
          }
        }, 0);
        return;
      }
      return send.apply(this, arguments);
    };
  }

  if (navigator.sendBeacon) {
    var beacon = navigator.sendBeacon.bind(navigator);
    try {
      navigator.sendBeacon = function (url, data) {
        if (blocked(url)) return true; // accepted, never sent
        return beacon(url, data);
      };
    } catch (e) {
      // A read-only method means no beacon protection on this host.
    }
  }

  var RealWebSocket = window.WebSocket;
  if (RealWebSocket) {
    var Guarded = function (url, protocols) {
      if (blocked(url)) throw new Error("WebSocket blocked");
      if (protocols === undefined) return new RealWebSocket(url);
      return new RealWebSocket(url, protocols);
    };
    Guarded.prototype = RealWebSocket.prototype;
    window.WebSocket = Guarded;
  }
}
