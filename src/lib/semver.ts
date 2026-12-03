/**
 * Strict `MAJOR.MINOR.PATCH` comparison for the driver-version gate. Any
 * other shape parses as "unknown", and comparisons involving an unknown
 * version are false so the gate fails open.
 */

type Version = [number, number, number];

function parseVersion(raw: string): Version | null {
  // Allow a leading "v" (GitHub release tags) but nothing else.
  const s = raw.startsWith("v") ? raw.slice(1) : raw;
  const parts = s.split(".");
  if (parts.length !== 3) return null;
  const nums: number[] = [];
  for (const p of parts) {
    if (!/^\d+$/.test(p)) return null;
    nums.push(Number(p));
  }
  return [nums[0], nums[1], nums[2]];
}

/** True iff `installed < required`. Returns `false` when either fails to parse (fail-safe). */
export function isOlderThan(installed: string, required: string): boolean {
  const a = parseVersion(installed);
  const b = parseVersion(required);
  if (!a || !b) return false;
  for (let i = 0; i < 3; i++) {
    if (a[i] !== b[i]) return a[i] < b[i];
  }
  return false;
}
