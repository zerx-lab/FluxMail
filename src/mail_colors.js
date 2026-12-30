// Shows a message made for white paper on the dark theme's paper.
//
// Nothing is inverted. A surface takes a color of the same hue and order of
// lightness that fits the dark paper; dark, middling and vivid surfaces stay
// as they are. Text and lines then get the contrast they had to what they lie
// on. An image's pixels never change: behind it stays the color it was made
// for, so what is see-through in it looks as its sender meant it to.
//
// `queries`: the page's media queries, `{ media, text }`. `report(light)`
// hears whether the message shows as sent, on light paper.
function mailColors(root, blockedImage, report) {
  // More elements than this take too long to work out before the first paint.
  var MOST = 8000;
  // How much of a surface's distance from white is kept from the dark paper.
  var SPREAD = 0.9;
  // Text fainter than this was hidden, or was not meant to be read.
  var FAINT = 1.5;
  var READABLE = 4.5;
  var WHITE = [255, 255, 255], BLACK = [0, 0, 0];
  var SIDES = ['top', 'right', 'bottom', 'left'];

  var queries = [];
  // `off`: the app is light. `auto`: adapt, unless that reads badly.
  // `dark`: adapt in any case. `light`: as sent, on light paper.
  var look = 'off', paper = WHITE, ink = BLACK, paperLab = null, inkContrast = 21;
  var undo = [], pictures = [], pixels = {}, reported = null;
  var known = {}, solved = {}, brush = null;

  function parse(css) {
    var hit = known[css];
    if (hit) return hit;
    var parts = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:\s*[,/]\s*([\d.]+)(%?))?\s*\)$/.exec(css);
    if (parts) {
      var alpha = parts[4] === undefined ? 1 : Number(parts[4]) / (parts[5] ? 100 : 1);
      hit = [Number(parts[1]), Number(parts[2]), Number(parts[3]), alpha];
    } else {
      // `oklch()`, `color()` and the like: let the engine convert it.
      if (!brush) {
        var canvas = document.createElement('canvas');
        canvas.width = canvas.height = 1;
        brush = canvas.getContext('2d', { willReadFrequently: true });
      }
      brush.clearRect(0, 0, 1, 1);
      brush.fillStyle = 'rgba(0,0,0,0)';
      brush.fillStyle = css;
      brush.fillRect(0, 0, 1, 1);
      var data = brush.getImageData(0, 0, 1, 1).data;
      hit = [data[0], data[1], data[2], data[3] / 255];
    }
    known[css] = hit;
    return hit;
  }
  function css(color) {
    return 'rgb(' + color.map(function (channel) { return Math.round(channel); }).join(', ') + ')';
  }
  function same(a, b) {
    return Math.abs(a[0] - b[0]) < 1 && Math.abs(a[1] - b[1]) < 1 && Math.abs(a[2] - b[2]) < 1;
  }
  function over(color, below) {
    var alpha = color[3];
    return [0, 1, 2].map(function (i) { return color[i] * alpha + below[i] * (1 - alpha); });
  }
  function linear(channel) {
    channel /= 255;
    return channel <= 0.04045 ? channel / 12.92 : Math.pow((channel + 0.055) / 1.055, 2.4);
  }
  function luminance(color) {
    return 0.2126 * linear(color[0]) + 0.7152 * linear(color[1]) + 0.0722 * linear(color[2]);
  }
  function contrast(a, b) {
    var x = luminance(a), y = luminance(b);
    return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
  }
  function toLab(color) {
    var r = linear(color[0]), g = linear(color[1]), b = linear(color[2]);
    var l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    var m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    var s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    return [
      0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
      1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
      0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s
    ];
  }
  // The display color of an OKLab one. One out of the display's reach loses
  // chroma, never lightness or hue.
  function fromLab(lightness, a, b) {
    function convert(share) {
      var l = Math.pow(lightness + share * (0.3963377774 * a + 0.2158037573 * b), 3);
      var m = Math.pow(lightness - share * (0.1055613458 * a + 0.0638541728 * b), 3);
      var s = Math.pow(lightness - share * (0.0894841775 * a + 1.291485548 * b), 3);
      return [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s
      ];
    }
    function fits(channels) {
      return channels.every(function (channel) { return channel > -0.0005 && channel < 1.0005; });
    }
    var channels = convert(1);
    if (!fits(channels)) {
      var least = 0, most = 1;
      for (var i = 0; i < 12; i++) {
        var middle = (least + most) / 2;
        if (fits(convert(middle))) least = middle;
        else most = middle;
      }
      channels = convert(least);
    }
    return channels.map(function (channel) {
      channel = Math.min(1, Math.max(0, channel));
      return 255 * (channel <= 0.0031308 ? channel * 12.92 : 1.055 * Math.pow(channel, 1 / 2.4) - 0.055);
    });
  }
  function smooth(from, to, value) {
    var t = Math.min(1, Math.max(0, (value - from) / (to - from)));
    return t * t * (3 - 2 * t);
  }

  // The dark theme's color for a surface. One curve without steps, so colors
  // close to each other stay close: white becomes the paper, tints a little
  // lighter than it, and what is dark or vivid already stays.
  function surface(color) {
    var key = 's' + css(color), hit = solved[key];
    if (hit) return hit;
    var lab = toLab(color);
    var folded = Math.min(lab[0], paperLab[0] + SPREAD * (1 - lab[0]));
    var vivid = smooth(0.07, 0.13, Math.hypot(lab[1], lab[2]));
    if (folded === lab[0] || vivid === 1) {
      hit = color;
    } else {
      // The paper's own tint, in full where the message was white.
      var still = (paperLab[0] + SPREAD) / (1 + SPREAD);
      var tint = (1 - vivid) * smooth(still, 1, lab[0]);
      hit = fromLab(
        folded + (lab[0] - folded) * vivid,
        lab[1] + paperLab[1] * tint,
        lab[2] + paperLab[2] * tint
      );
    }
    solved[key] = hit;
    return hit;
  }
  // The color for a mark that lay on `before` and lies on `after`: its hue,
  // with the contrast it had, `least` where that was less, and no more than
  // the theme's own text has.
  function mark(color, before, after, least) {
    if (same(before, after)) return color;
    var key = [css(color), css(before), css(after), least].join();
    var hit = solved[key];
    if (hit) return hit;
    var had = contrast(color, before);
    if (had < FAINT) {
      hit = surface(color);
    } else {
      var up = contrast(WHITE, after), down = contrast(BLACK, after);
      var lighter = up >= READABLE || up >= down;
      var wanted = Math.min(
        Math.max(had, least),
        Math.max(READABLE, contrast(ink, after)),
        lighter ? up : down
      );
      var lab = toLab(color), low = 0, high = 1;
      for (var i = 0; i < 14; i++) {
        var middle = (low + high) / 2;
        var enough = contrast(fromLab(middle, lab[1], lab[2]), after) >= wanted;
        var above = luminance(fromLab(middle, lab[1], lab[2])) >= luminance(after);
        if (lighter ? enough && above : !enough || above) high = middle;
        else low = middle;
      }
      hit = fromLab(lighter ? high : low, lab[1], lab[2]);
    }
    solved[key] = hit;
    return hit;
  }

  // Whether the element draws in its text color: text of its own, a list's
  // marker, an image's description, or the line under what it holds.
  function writes(el) {
    if (/^(LI|IMG|A|U|S|INS|DEL|STRIKE)$/.test(el.tagName)) return true;
    for (var node = el.firstChild; node; node = node.nextSibling) {
      if (node.nodeType === 3 && /\S/.test(node.data)) return true;
    }
    return false;
  }
  function letters(el) {
    var count = 0;
    for (var node = el.firstChild; node; node = node.nextSibling) {
      if (node.nodeType === 3) count += node.data.replace(/\s+/g, '').length;
    }
    return count;
  }

  // Reads the whole message as it was sent and works out what to change,
  // writing nothing yet: the engine computes the styles once.
  function plan() {
    var changes = [], images = [], contrasts = new Map();
    function visit(el, before, after, kept, inherited) {
      var style = getComputedStyle(el);
      var outerBefore = before, outerAfter = after;
      var fill = parse(style.backgroundColor);
      if (style.backgroundImage !== 'none') {
        // Its colors are unknown here: what lies on a picture or a gradient
        // was made for it, and stays with it.
        before = over(fill, before);
        if (fill[3] < 1 && !same(before, after)) {
          changes.push([el, 'background-color', css(before)]);
        }
        after = before;
        kept = true;
      } else if (fill[3] > 0) {
        var solid = over(fill, before);
        // A light button on a surface that stays dark stands out from it.
        var button = same(before, after) && luminance(after) < 0.18
          && (el.tagName === 'A' || style.display.indexOf('inline') === 0);
        var next = kept || button ? solid : surface(solid);
        if (!same(next, solid) || (fill[3] < 1 && !same(before, after))) {
          changes.push([el, 'background-color', css(next)]);
        }
        before = solid;
        after = next;
      }
      if (writes(el)) {
        var color = parse(style.color);
        if (color[3] > 0) {
          var shown = over(color, before);
          var text = mark(shown, before, after, READABLE);
          contrasts.set(el, contrast(shown, before));
          if (inherited || !same(text, shown)) {
            changes.push([el, 'color', css(text)]);
            inherited = true;
          }
        }
      }
      SIDES.forEach(function (side) {
        var line = style.getPropertyValue('border-' + side + '-style');
        if (line === 'none' || line === 'hidden') return;
        if (!(parseFloat(style.getPropertyValue('border-' + side + '-width')) > 0)) return;
        var edge = parse(style.getPropertyValue('border-' + side + '-color'));
        if (!edge[3]) return;
        var drawn = over(edge, outerBefore);
        // A frame in its surface's own color stays part of that surface.
        var next = same(drawn, before) ? after : mark(drawn, outerBefore, outerAfter, 0);
        if (inherited || !same(next, drawn)) {
          changes.push([el, 'border-' + side + '-color', css(next)]);
        }
      });
      if (el.tagName === 'IMG' && !same(before, after)) {
        images.push({ el: el, before: before, after: after, plate: false, bare: null });
      }
      for (var child = el.firstElementChild; child; child = child.nextElementSibling) {
        visit(child, before, after, kept, inherited);
      }
    }
    visit(root, WHITE, paper, false, false);
    return { changes: changes, images: images, contrasts: contrasts };
  }

  // Whether the page as it is now reads on the dark paper: no text that was
  // readable as sent got lost, and little of it lies on glaring surfaces.
  // `contrasts`: what each text had as sent.
  function reads(contrasts) {
    var all = 0, lost = 0, bright = 0;
    function visit(el, below, unsure) {
      var style = getComputedStyle(el);
      if (style.display === 'none') return;
      below = over(parse(style.backgroundColor), below);
      // A picture's own colors are not known here.
      unsure = unsure || style.backgroundImage !== 'none';
      var count = style.visibility === 'hidden' ? 0 : letters(el);
      if (count) {
        all += count;
        if (luminance(below) > 0.4) bright += count;
        var color = parse(style.color);
        var had = contrasts.get(el);
        if (!unsure && had >= 3 && contrast(over(color, below), below) < 3) lost += count;
      }
      for (var child = el.firstElementChild; child; child = child.nextElementSibling) {
        visit(child, below, unsure);
      }
    }
    visit(root, paper, false);
    return lost <= all * 0.02 && bright <= all * 0.5;
  }

  function change(el, property, value) {
    undo.push([el, property, el.style.getPropertyValue(property), el.style.getPropertyPriority(property)]);
    el.style.setProperty(property, value, 'important');
  }
  function restore() {
    for (var i = undo.length - 1; i >= 0; i--) {
      var was = undo[i];
      if (was[2]) was[0].style.setProperty(was[1], was[2], was[3]);
      else was[0].style.removeProperty(was[1]);
    }
    undo = [];
    pictures = [];
  }

  // Whether what an image shows of itself stands out from `below` anyway.
  function standsOut(image, below) {
    var solid = 0, clear = 0;
    for (var i = 0; i + 3 < image.length; i += 4) {
      if (image[i + 3] < 128) continue;
      solid++;
      if (contrast([image[i], image[i + 1], image[i + 2]], below) >= 2.5) clear++;
    }
    return solid > 0 && clear >= solid * 0.85;
  }
  // Puts the color an image was made for behind it once it is there. An
  // opaque one covers it. Spacers are see-through dots drawn large, and must
  // stay unseen.
  function back(picture) {
    var el = picture.el, known = pixels[el.src];
    var dot = Math.min(el.naturalWidth, el.naturalHeight) <= 2;
    var plate = el.complete && !dot && el.getAttribute('src') !== blockedImage
      && !(known && standsOut(known, picture.after));
    if (plate === picture.plate) return;
    picture.plate = plate;
    if (plate) {
      picture.bare = [
        el.style.getPropertyValue('background-color'), el.style.getPropertyPriority('background-color')
      ];
      change(el, 'background-color', css(picture.before));
    } else {
      el.style.setProperty('background-color', picture.bare[0], picture.bare[1]);
    }
  }

  // Answers the message's own light and dark styles for what shows, not for
  // what the system or the web view happens to say.
  var SCHEME = /\(\s*prefers-color-scheme\s*(?::\s*(dark|light|no-preference)\s*)?\)/gi;
  function answer(text, dark) {
    return text.replace(SCHEME, function (_, scheme) {
      var holds = !scheme || scheme.toLowerCase() === (dark ? 'dark' : 'light');
      return holds ? '(min-width: 0px)' : '(max-width: 0px)';
    });
  }
  function pin(dark) {
    queries.forEach(function (query) {
      var text = answer(query.pinned || query.text, dark);
      if (query.media.mediaText !== text) query.media.mediaText = text;
    });
  }
  function hasDarkStyles() {
    return queries.some(function (query) {
      return /prefers-color-scheme\s*:\s*dark/i.test(query.text);
    });
  }

  function adapt() {
    if (root.getElementsByTagName('*').length > MOST) return false;
    var sent = plan();
    if (hasDarkStyles()) {
      pin(true);
      if (reads(sent.contrasts)) return true;
      pin(false);
    }
    sent.changes.forEach(function (item) { change(item[0], item[1], item[2]); });
    pictures = sent.images;
    pictures.forEach(back);
    return look === 'dark' || reads(sent.contrasts);
  }
  function show() {
    restore();
    pin(false);
    var light = look === 'light';
    if (look === 'auto' || look === 'dark') {
      try {
        light = !adapt();
      } catch (_) {
        // Nested deeper than the stack: such a page shows as sent.
        light = true;
      }
      if (light) {
        restore();
        pin(false);
      }
    }
    if (look !== 'off' && light !== reported) {
      reported = light;
      report(light);
    }
  }
  function hex(color) {
    return [1, 3, 5].map(function (at) { return parseInt(color.slice(at, at + 2), 16); });
  }

  return {
    // The media queries, whose `pinned` text is final but for the scheme.
    watch: function (list) { queries = list; },
    // `look`, then the theme's paper and text as `#rrggbb`.
    set: function (next, nextPaper, nextInk) {
      if (next !== 'off') {
        paper = hex(nextPaper);
        ink = hex(nextInk);
        paperLab = toLab(paper);
        solved = {};
      }
      look = next;
      show();
    },
    // The styles in force changed with the page's width.
    refresh: show,
    imageLoaded: function (el) {
      pictures.forEach(function (picture) {
        if (picture.el === el) back(picture);
      });
    },
    // A few RGBA pixels of the image at `src`, which the page cannot read.
    describe: function (src, data) {
      pixels[src] = data;
      pictures.forEach(function (picture) {
        if (picture.el.src === src) back(picture);
      });
    }
  };
}
