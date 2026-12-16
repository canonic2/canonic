import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const source = readFileSync(new URL('../crates/testrun-browser/src/browser/preparation/firefox_capture.js', import.meta.url), 'utf8');
function capture({ dpr, viewport, rectTop, origin, quality = 85 }) {
  let args;
  const window = { screenY: 32, mozInnerScreenY: 32 + origin };
  const context = {
    _window: window, viewport, devicePixelRatio: dpr, rect: { top: rectTop },
    quality, width: 1280, height: 720, screencastClient: 'client', docShell: 'shell',
    screencastService: { startScreencast(...values) { args = values; return 'capture'; } },
  };
  vm.runInNewContext(source, context);
  assert.equal(context._screencastId, 'capture');
  return args;
}

test('native screencast clips physical content without window decoration or fixed DPI assumptions', () => {
  for (const [dpr, origin, rectTop] of [[1, 74, 98], [2, 37, 98], [1.5, 20, 70]]) {
    for (const viewport of [{ width: 1280, height: 720 }, { width: 959, height: 599 }, { width: 640, height: 480 }]) {
      const args = capture({ dpr, viewport, rectTop, origin });
      assert.deepEqual(args.slice(0, 5), ['client', 'shell', 1280, 720, 85]);
      assert.deepEqual(args.slice(5), [Math.round(viewport.width * dpr), Math.round(viewport.height * dpr), dpr * (rectTop - origin)]);
    }
  }
  assert.equal(capture({ dpr: 1, origin: 0, rectTop: 0, viewport: { width: 0, height: 0 }, quality: 0 })[4], 90);
});

test('unknown or negative native geometry refuses capture', () => {
  for (const input of [{ dpr: NaN }, { dpr: 0 }, { origin: Infinity }, { origin: 101 }, { viewport: { width: -1, height: 720 } }]) {
    assert.throws(() => capture({ dpr: 2, origin: 37, rectTop: 98, viewport: { width: 1280, height: 720 }, ...input }), /geometry is unavailable/);
  }
});
