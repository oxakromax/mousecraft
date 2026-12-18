mousecraft for Windows (alpha)

This build is an untested alpha: it has not been tried with a real mouse on
real hardware. Use it at your own risk.

Start
  Keep mousecraft.exe and mousecraftd.exe in the same folder. Open
  mousecraft.exe (the settings window) and press "Start daemon". mousecraftd.exe
  is what remaps the mouse; closing the settings window leaves it running.
  "Start at login" makes the daemon start when you sign in. If you move the
  folder, switch it off and on again.

Config
  %APPDATA%\mousecraft\config.toml

Quit the daemon
  It has no window or tray icon. End mousecraftd.exe in Task Manager, or run:
  taskkill /IM mousecraftd.exe /F

Licence
  MIT or Apache-2.0, at your option. See LICENSE-MIT and LICENSE-APACHE.
