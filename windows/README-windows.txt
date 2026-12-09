WinConky — a conky port for Windows
===================================

Run winconky.exe. On the first start it writes the Glass theme to
%APPDATA%\conky\conky.conf and shows it in the top right corner of the desktop.
The tray icon has the menu: show / hide, reload, edit the config, start with Windows, quit.
The config is reloaded automatically when the file is saved.

Config search order:
  -c FILE
  %USERPROFILE%\.config\conky\conky.conf
  %APPDATA%\conky\conky.conf
  %USERPROFILE%\.conkyrc

Command line (winconky --help):
  -o            print to the console instead of drawing a window
  -s FILE.png   render the widget to a PNG and exit
  --sensors     list every sensor WinConky can read (temperatures, fans, GPU, battery) and its source
  --report      dump everything the machine reports, raw: .\winconky.exe --report > report.txt

Windows does not let ordinary programs read the CPU die temperature or motherboard fans. When
LibreHardwareMonitor (or OpenHardwareMonitor) is running, WinConky takes the CPU, GPU and fan
sensors from it. Without it: ACPI thermal zones (when the firmware provides them; a zone that
shows the same number for three minutes is a firmware constant and is ignored) and the GPU
temperature / fan from the graphics driver. A dash means there is no sensor. Battery cycles are
shown only when the firmware reports them.

Windows 11 24H2+ gives programs the Wi-Fi SSID only with location access (Settings -> Privacy ->
Location -> Let desktop apps access your location). Without it WinConky shows the network name
Windows uses, the signal from RSSI and the adapter's link rate.

SmartScreen may warn about an unknown publisher (the binary is not signed):
More info -> Run anyway.

Source and documentation: https://github.com/a-tsurkan/macconky
License: MIT
