# Changelog

Alle wichtigen Änderungen werden automatisch aus der jeweiligen GitHub-Release-Beschreibung übernommen.

## v0.2.0 (2027-01-01)

### Neu
- **Natives macOS Core Audio Process Tap EQ-Backend:** Systemweiter Echtzeit-EQ auf macOS 14.2+ direkt über Core Audio Process Taps – komplett ohne SoundSource oder zusätzliche Audio Units.

### Verbesserungen & Fixes
- **SoundSource & AU entfernt:** Alle SoundSource-/Audio-Unit-Abhängigkeiten, Plist-Synchronisation und Menüeinträge wurden entfernt; macOS nutzt ausschließlich die native Process-Tap-Engine.
- **Messungs- & Bypass-Stabilität:** Loudness-Matched-Bypass wird vor Messungen sauber auf 0 dB Flat geschaltet, und nach Berechtigungs- oder Startfehlern bleiben die EQ-Steuerungen direkt erneut nutzbar.
- **UI & Build (macOS):** `Info.plist` enthält `NSAudioCaptureUsageDescription` (`LSMinimumSystemVersion` 14.2), alle macOS-Tests und Layout-Lint-Checks sind grün, und die Windows-Kompatibilität bleibt über Stubs erhalten.

## v0.1.0 (2027-01-01)

### Neu
- **Native Blood-App (Windows & macOS):** Vollständiger Port auf nativen GPU-gerenderten Blood-Build mit WASAPI / CoreAudio.
- **Messungs-Export & -Import (.csv):** Komplette Raum-Messungen (Roh-Frequenzgang + Metadaten) im Verlauf und in der Ergebnis-Ansicht exportieren und importieren – inklusive freiem Umschalten zwischen allen drei Zielkurven (**Harman**, **Studio**, **Flat**).
- **Auto-Update (GitHub Releases):** Integrierte Update-Prüfung und automatische Installation für Windows (.exe) und macOS (.zip) direkt aus dem Audio-Setup-Drawer und der Titlebar.

### Verbesserungen & Fixes
- **Verlauf-Benachrichtigungen:** Toast-Notifications im Verlauf als schwebendes Overlay umgesetzt, sodass kein Layout-Shift mehr entsteht.
