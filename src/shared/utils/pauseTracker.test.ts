import assert from "node:assert/strict";
import { test } from "node:test";
import { UiPauseTracker } from "./pauseTracker.ts";

test("a pause this window asked for is claimed once", () => {
	const tracker = new UiPauseTracker();
	tracker.mark("a", 1000);
	assert.equal(tracker.claim("a", 1200), true);
	assert.equal(tracker.claim("a", 1300), false);
	assert.equal(tracker.claim("b", 1300), false);
});

test("a pause the engine reports late is no longer claimed", () => {
	const tracker = new UiPauseTracker();
	tracker.mark("a", 1000);
	assert.equal(tracker.claim("a", 7000), false);
});

test("pausing everything claims every task for a few seconds", () => {
	const tracker = new UiPauseTracker();
	tracker.markAll(1000);
	assert.equal(tracker.claim("a", 2000), true);
	assert.equal(tracker.claim("b", 5999), true);
	assert.equal(tracker.claim("c", 6001), false);
});
