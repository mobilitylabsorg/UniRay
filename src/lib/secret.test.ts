import assert from "node:assert/strict";
import { test } from "vitest";

import { tapCounter } from "./secret.ts";

test("seven quick taps are the key, slow ones are not", () => {
  const quick = tapCounter(7, 3000);
  const results = [0, 100, 200, 300, 400, 500, 600].map((at) => quick(at));
  assert.deepEqual(results, [false, false, false, false, false, false, true]);

  const slow = tapCounter(7, 3000);
  assert.equal([0, 1000, 2000, 3000, 4000, 5000, 6000].some((at) => slow(at)), false);
});
