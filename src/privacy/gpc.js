// Global Privacy Control and Do Not Track, as the page sees them.
//
// These are JavaScript-visible signals, not the `Sec-GPC` header: the
// engine this browser runs on exposes no request-header seam. A page that
// asks `navigator.globalPrivacyControl` gets the honest answer; one that
// only reads the header does not. `PRIVACY.md` says so.
function installPrivacySignals() {
  var lock = function (target, name, value) {
    try {
      Object.defineProperty(target, name, {
        configurable: true,
        get: function () {
          return value;
        },
      });
    } catch (e) {
      // A host that froze the property keeps its own answer.
    }
  };
  if (typeof Navigator !== "undefined") {
    lock(Navigator.prototype, "globalPrivacyControl", true);
    lock(Navigator.prototype, "doNotTrack", "1");
  }
  lock(window, "doNotTrack", "1");
  lock(window, "globalPrivacyControl", true);
}
