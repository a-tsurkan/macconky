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
  --sensors     list temperature sensors and fans

Windows does not let ordinary programs read CPU core temperatures and fan speeds: WinConky shows
ACPI thermal zones (when the firmware provides them) and the GPU temperature / fan from the
graphics driver. A dash means there is no sensor.

SmartScreen may warn about an unknown publisher (the binary is not signed):
More info -> Run anyway.

Source and documentation: https://github.com/a-tsurkan/macconky
License: MIT
