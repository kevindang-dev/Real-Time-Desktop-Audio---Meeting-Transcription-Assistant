# StealthVoice Copilot

Screen-share invisible, real-time meeting & interview copilot with an **Anti-Eye-Tracking HUD** and **Adaptive Lexical Teleprompter**, built with **Tauri v2 + Rust + React/TypeScript**.

## Core Capabilities

1. **Real-Time System Audio Loopback & VAD (`src-tauri/src/audio/`)**
   - Captures Windows system output directly via WASAPI Loopback (`cpal` on default output device) without virtual audio cables, downmixing and resampling to 16kHz mono PCM.
   - Adaptive RMS Voice Activity Detector (`VadProcessor`) with 300ms pre-roll ring buffer and configurable end-of-utterance silence hangover (default `950ms`).
   - Low-latency STT (`Groq Whisper`, `Deepgram Nova-2`, `OpenAI Whisper`) chained into SSE token-streaming LLMs (`Gemini Flash`, `Groq Llama 3.3`, `OpenAI`) grounded in your CV/personal context and conversation history.

2. **Screen-Share Stealth (`src-tauri/src/stealth.rs`)**
   - **Windows**: Applies `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` (`0x00000011`), `WS_EX_TOOLWINDOW` (hidden from Taskbar and `Alt+Tab`), `WS_EX_TOPMOST`, frameless glassmorphism (`rgba(15, 23, 42, 0.78)`), and `WS_EX_TRANSPARENT` click-through toggle.
   - **macOS**: Configures `NSWindow.sharingType = .none` and Tauri content protection.
   - **Global Hotkeys (no focus steal)**:
     - `Alt + H`: Emergency Hide / Show HUD
     - `Alt + P`: Pause / Resume Teleprompter
     - `Alt + Up / Down`: Adjust `BaseWPM` (±10 WPM)
     - `Alt + C`: Clear screen & cancel active generation
     - `Alt + K`: Toggle Click-Through mode

3. **Anti-Eye-Tracking HUD (`src/styles/hud.css`, `src/components/TeleprompterHUD.tsx`)**
   - Automatically snaps to **Top-Center** (`y = 8px`) right beneath the webcam bezel.
   - Constrained narrow reading column (`420px–480px`, default `450px`, `17px` high-contrast typography) with a center **Focal Zone** and `0.45` opacity dimming outside the active focus band.

4. **Adaptive Lexical Teleprompter (`src/engine/lexicalPacer.ts`)**
   - `BaseWPM = 145` (~414ms/word).
   - `1.7x` dwell multiplier for words `>= 8` characters.
   - `2.2x` dwell multiplier + subtle interpunct syllable markers (`i·dem·po·ten·cy`) for words `>= 11` characters, technical dictionary terms, ALL-CAPS acronyms, and `camelCase`/`PascalCase` identifiers.
   - Natural breath pauses: `+280ms` on `,`/`;`/`:` and `+550ms` on `.`/`?`/`!`.

## Development & Verification

```powershell
npm install
npm test
npm run build
cd src-tauri && cargo test
npx tauri build --no-bundle
```
