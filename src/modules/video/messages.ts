// Plain words for common raw stream errors. The raw text stays available
// as a tooltip for support staff.

const RULES: Array<[RegExp, string]> = [
  [/\(401\)|unauthori[sz]ed|credential|password|auth/i, "The recorder refused the sign-in."],
  [/\(404\)|not found/i, "The camera has no such stream."],
  [/simultaneous live streams|viewer limit|too many|max(imum)? viewers/i, "Live stream limit reached. Use a smaller grid, or raise the limit in Settings › Streaming."],
  [/timed? ?out/i, "The camera did not answer."],
  [/refused|unreachable|no route|connect|network|reset|closed|eof/i, "Cannot reach the recorder."],
  [/h\.?265|hevc|decod|codec|unsupported/i, "This video format cannot be shown here."],
  [/session ended|locked/i, "Signed out."],
  [/channel stopped|stopped/i, "The stream stopped."],
];

/** A short, plain message for a raw stream error, or the raw text when none fits. */
export function plainStreamError(raw: string): string {
  const text = raw.trim();
  if (!text) return "";
  for (const [re, plain] of RULES) if (re.test(text)) return plain;
  return text;
}
