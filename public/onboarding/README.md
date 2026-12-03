# Onboarding screenshots

Screenshots for the post-install "configure your conferencing apps" screen
(`src/components/onboarding/ConfigureConferencingAppsScreen.tsx`):

- `zoom.webp`      — Zoom → Settings → Audio → Microphone, with "Klaar" selected
- `meet.webp`      — Google Meet → Settings ⚙ → Audio → Microphone
- `facetime.webp`  — FaceTime → Video menu → Microphone
- `slack.webp`     — Slack huddle → microphone picker

Capture at 2× (Retina), crop to ~4:3, export as WebP at reasonable
compression (target under 200 KB each). Files live in `public/onboarding/`
because the component references them via Vite's `/onboarding/<name>.webp`
static-asset path; a different extension needs a matching change to its
`src` paths. A missing file renders as a blank tile with the caption
visible — an intentional graceful fallback.
