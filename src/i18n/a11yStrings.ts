// Accessible names for controls whose visible text doesn't name them:
// icon buttons, switches, selects, the EQ canvas, panel regions, and the
// state-dependent mute / record / playback buttons.
//
// Not every accessible string comes from here. Labels that repeat visible
// text or describe a single fixed element are written inline at the call
// site: knobs fall back to their visible label, meters take an `ariaLabel`
// prop ("Input level", "Compressor gain reduction", …), and the About
// dialog's contact links and the clip alert carry their own text. Move a
// string here when it needs interpolation or is shared between components.
//
// Why function-shaped accessors (not a flat string map):
//   • Interpolation entries (e.g. "Band 3", "Compressor enabled") must be
//     functions; making non-interpolated entries also functions keeps the
//     call-site shape uniform (`a11y.foo()` everywhere).
//   • A future swap to a real i18n framework (i18next / Fluent / ICU) is
//     mechanical — replace the function bodies with calls into the
//     framework, leave call sites untouched.
//
// Strings are English. There is no locale loader and no async.

export const a11y = {
  // ── DSP chain panels ──────────────────────────────────────────────────
  panel: {
    noiseGate: () => "Noise gate",
    eq: () => "Parametric EQ",
    deEsser: () => "De-esser",
    compressor: () => "Compressor",
    limiter: () => "Limiter",
    recordPlayback: () => "Record and playback",
    dspChain: () => "DSP chain",
    dspChainBypassed: () => "DSP chain (bypassed)",
  },

  // ── Bypass toggle ─────────────────────────────────────────────────────
  bypassToggle: (label: string | undefined) =>
    label ? `${label} enabled` : "enabled",

  // ── Header / device / processing ──────────────────────────────────────
  inputDeviceSelect: () => "Input device",
  processingToggle: () => "Processing on/off",
  autoLaunchToggle: () => "Launch at login",

  // ── Global mute ────────────────────────────────────────────────────────
  // Two distinct labels because aria-pressed alone isn't enough — VoiceOver
  // announces the state, but the *action* must read naturally in both
  // states ("Mute microphone" / "Unmute microphone"), not the conjugated
  // toggle name ("Mute toggle, pressed").
  muteButton: {
    mute: () => "Mute microphone",
    unmute: () => "Unmute microphone",
  },
  hotkeyWarningDismiss: () => "Dismiss hotkey warning",

  // ── Profile actions ───────────────────────────────────────────────────
  profileNameInput: () => "Profile name",

  // ── EQ band controls ──────────────────────────────────────────────────
  eqBandSwitch: (index: number) => `Band ${index}`,
  filterTypeSelect: () => "Filter type",

  // ── Record / playback transport ───────────────────────────────────────
  recordButton: {
    start: () => "Start recording",
    stop: () => "Stop recording",
    unavailableEngine: () => "Recording unavailable — engine not running",
    unavailablePlaying: () => "Stop playback before recording",
  },
  playRecording: () => "Play recording",
  stopPlayback: () => "Stop playback",
  playbackDeviceSelect: () => "Listen on (playback device)",

  // ── EQ canvas + spectrum overlay ──────────────────────────────────────
  eqCanvas: () =>
    "EQ frequency response and live spectrum overlay. Use the band controls below to adjust frequency, gain, and Q via keyboard.",

  // ── Banners / dismiss buttons ─────────────────────────────────────────
  dismissEngineError: () => "Dismiss error",
  dismissProfileError: () => "Dismiss profile error",
  dismissUpdateNotification: () => "Dismiss update notification",
  dialogClose: () => "Close",
} as const;

export type A11yStrings = typeof a11y;
