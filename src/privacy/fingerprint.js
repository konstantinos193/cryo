// Fingerprint deflection: the same drawing does not hash to the same
// pixels for two windows, and the machine's shape (cores, memory, GPU) is
// reported as a common one rather than this one.
//
// The noise is ±1 on a fifth of the canvas's pixels. That is invisible,
// stable within the window (a site that reads the same canvas twice gets
// the same answer), and different in the next window. Audio fingerprinting
// and timezone are not touched; `PRIVACY.md` lists them as gaps rather
// than pretending otherwise.
function installFingerprintProtection(cfg) {
  var seed = (cfg && cfg.seed) | 0;
  var pick = function (min, span) {
    return min + (Math.abs(seed) % span);
  };
  var clamp = function (value) {
    return value < 0 ? 0 : value > 255 ? 255 : value;
  };
  var noise = function (x, y, channel) {
    var h =
      (seed ^
        Math.imul(x + 1, 374761393) ^
        Math.imul(y + 1, 668265263) ^
        Math.imul(channel + 1, 2246822519)) |
      0;
    h = Math.imul(h ^ (h >>> 13), 1274126177) | 0;
    h = (h ^ (h >>> 16)) >>> 0;
    return (h % 3) - 1;
  };
  var lock = function (target, name, value) {
    try {
      Object.defineProperty(target, name, {
        configurable: true,
        get: function () {
          return value;
        },
      });
    } catch (e) {
      // The property is the host's to keep.
    }
  };

  if (typeof Navigator !== "undefined") {
    // The real numbers are a strong quasi-identifier and mean nothing to
    // a page that just wants to pick a worker count.
    lock(Navigator.prototype, "hardwareConcurrency", pick(2, 3));
    lock(Navigator.prototype, "deviceMemory", pick(2, 3) * 2);
  }

  var farble = function (data, width) {
    if (!data || !width) return;
    // Every fifth pixel: 4 channels × 5 pixels = 20 bytes.
    for (var i = 0; i + 2 < data.length; i += 20) {
      var pixel = i / 4;
      var x = pixel % width;
      var y = (pixel / width) | 0;
      data[i] = clamp(data[i] + noise(x, y, 0));
      data[i + 1] = clamp(data[i + 1] + noise(x, y, 1));
      data[i + 2] = clamp(data[i + 2] + noise(x, y, 2));
    }
  };

  var contextProto =
    typeof CanvasRenderingContext2D !== "undefined"
      ? CanvasRenderingContext2D.prototype
      : null;
  var readImage = contextProto && contextProto.getImageData;
  if (readImage) {
    contextProto.getImageData = function () {
      var out = readImage.apply(this, arguments);
      try {
        farble(out.data, out.width);
      } catch (e) {
        // A zero-sized read has nothing to farble.
      }
      return out;
    };
  }

  var canvasProto =
    typeof HTMLCanvasElement !== "undefined"
      ? HTMLCanvasElement.prototype
      : null;
  var snapshot = function (canvas) {
    if (!readImage || !canvas.width || !canvas.height) return null;
    var copy = document.createElement("canvas");
    copy.width = canvas.width;
    copy.height = canvas.height;
    var context = copy.getContext("2d");
    if (!context) return null;
    context.drawImage(canvas, 0, 0);
    var image = readImage.call(context, 0, 0, canvas.width, canvas.height);
    farble(image.data, image.width);
    context.putImageData(image, 0, 0);
    return copy;
  };
  if (canvasProto && readImage) {
    var dataUrl = canvasProto.toDataURL;
    if (dataUrl) {
      canvasProto.toDataURL = function () {
        try {
          var copy = snapshot(this);
          if (copy) return dataUrl.apply(copy, arguments);
        } catch (e) {
          // A tainted canvas throws the same way below.
        }
        return dataUrl.apply(this, arguments);
      };
    }
    var toBlob = canvasProto.toBlob;
    if (toBlob) {
      canvasProto.toBlob = function () {
        try {
          var copy = snapshot(this);
          if (copy) return toBlob.apply(copy, arguments);
        } catch (e) {
          // Same as above: the caller's own security error.
        }
        return toBlob.apply(this, arguments);
      };
    }
  }

  var hideGpu = function (proto) {
    if (!proto || !proto.getParameter) return;
    var getParameter = proto.getParameter;
    proto.getParameter = function (parameter) {
      // 37445 / 37446 are UNMASKED_VENDOR_WEBGL and
      // UNMASKED_RENDERER_WEBGL: the two strings that name the card.
      if (parameter === 37445) return "Google Inc.";
      if (parameter === 37446) return "Google SwiftShader";
      return getParameter.apply(this, arguments);
    };
  };
  if (typeof WebGLRenderingContext !== "undefined") {
    hideGpu(WebGLRenderingContext.prototype);
  }
  if (typeof WebGL2RenderingContext !== "undefined") {
    hideGpu(WebGL2RenderingContext.prototype);
  }
}
