/** `pref.code.line_height` é em % (100 a 160); fora disso, `null`. */
export function parseLineHeightPref(raw: string | null | undefined): number | null {
  if (raw == null || raw.trim() === "") return null;
  const percent = Number(raw);
  if (!Number.isInteger(percent) || percent < 100 || percent > 160) return null;
  return percent / 100;
}
