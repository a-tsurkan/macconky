# MacConky — порт conky для macOS (и WinConky для Windows)

Нативный (Swift + AppKit) системный монитор на рабочем столе, совместимый с конфигами
[conky](https://github.com/brndnmtthws/conky). Читает те же `conky.conf` / `.conkyrc`
(современный Lua-синтаксис 1.10+ и старый синтаксис 1.9 с `TEXT`), понимает те же переменные
`${cpu}`, `${membar}`, `${cpugraph}`, `${top}`, `${execi}`, `${if_up}`… и рисует
полупрозрачное окно поверх обоев и под иконками рабочего стола.

![screenshot](docs/screenshot.png)

Без зависимостей: только системные фреймворки. Release-сборка расходует 1–3 % одного ядра CPU и около 50–70 МБ памяти.

## Установка из релиза

1. Скачайте `MacConky-x.y.z.zip` со страницы [Releases](../../releases) и распакуйте. Сборка универсальная:
   Apple Silicon и Intel, macOS 12+.
2. Приложение подписано ad-hoc, без нотаризации Apple, поэтому при первом запуске снимите карантин:

   ```bash
   xattr -dr com.apple.quarantine MacConky.app
   ```

3. Перенесите `MacConky.app` в `~/Applications` или `/Applications` и запустите. Иконка появится в строке меню,
   конфиг — в `~/.config/conky/conky.conf`. Тема Glass лежит рядом в релизе (`glass.conf`): скопируйте её
   в `~/.config/conky/conky.conf`.

## Сборка из исходников

```bash
make            # собрать dist/MacConky.app
make run        # запустить из исходников со встроенным конфигом
make install    # ~/Applications/MacConky.app + ~/.local/bin/macconky
make config     # записать конфиг по умолчанию в ~/.config/conky/conky.conf
make autostart  # запуск при входе в систему (LaunchAgent)
```

`make no-autostart` / `make uninstall` удаляют автозапуск или приложение целиком. `make release` собирает
универсальный zip для релиза в `dist/release/`.

Нужны Xcode Command Line Tools (Swift 5.9+) и macOS 12+. Поддерживаются Apple Silicon и Intel.

## Windows: WinConky

В папке [`windows/`](windows) — порт на Rust для Windows 10 и 11 (x64 и ARM64): тот же формат конфига,
те же переменные и тема Glass ([`themes/glass-windows.conf`](themes/glass-windows.conf)).

<img src="docs/windows.png" width="284" alt="WinConky, тема Glass">

1. Скачайте `WinConky-x.y.z-x64.zip` (или `-arm64.zip`) со страницы [Releases](../../releases) и распакуйте.
2. Запустите `winconky.exe`. Бинарник не подписан: SmartScreen предупредит о неизвестном издателе —
   «Подробнее» → «Выполнить в любом случае».
3. При первом запуске тема Glass записывается в `%APPDATA%\conky\conky.conf`. Меню иконки в трее:
   показать / скрыть, перечитать и редактировать конфиг, автозапуск с Windows, выход.
   Конфиг перечитывается сам при сохранении файла.
   Если конфиг — нетронутая тема по умолчанию из прошлой версии, после обновления он сам заменяется новой
   (старый остаётся рядом как `conky.conf.bak`); отредактированный конфиг не трогается.

Окно прозрачно для мыши, лежит на слое рабочего стола и поднимается поверх, когда нажато «Свернуть все» (Win+D).
Текст растрируется DirectWrite с хинтингом и, как остальной текст Windows, сглаживается ClearType, если он включён
в системе (`windows_font_smoothing = 'cleartype'` / `'grayscale'` задаёт режим явно).
В теме Glass панель просто полупрозрачная (`own_window_argb_value`). Размытие под панелью: `windows_blur = true`
(Windows 11 размывает весь прямоугольник окна, поэтому за скруглёнными углами видно размытие) (на виртуальных машинах без видеокарты выключается само, там DWM рисует его чёрным); ключи `windows_*` (`windows_corner_radius`, `windows_bar_radius`,
`windows_graph_style`…) работают так же, как `macos_*`, и macOS-темы открываются без правок.

Отличия от macOS-версии:

- температуру кристалла CPU и обороты вентиляторов материнской платы Windows обычным программам не отдаёт.
  Если запущен [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor)
  (или OpenHardwareMonitor), WinConky берёт из него температуру CPU (Package / Tctl), GPU и все вентиляторы.
  Без него — ACPI-зоны прошивки; зоны, которые три минуты показывают одно и то же число (заглушка
  прошивки, а не датчик), не показываются: зона учитывается, только когда её значение хоть раз изменилось. Нет датчика — в теме прочерк. Загрузка GPU считается по
  статистике движков видеоядра, как в диспетчере задач; температура и вентилятор видеокарты — из драйвера;
- число циклов и износ батареи есть, только если их отдаёт прошивка (ACPI `_BIX`; если в драйвере 0, WinConky
  смотрит ещё WMI-класс `BatteryCycleCount`, а на ноутбуках GIGABYTE Aero / AORUS — контроллер через WMI-драйвер
  GIGABYTE `GB_WMIACPI_Get`: `getBattCyc`, `GetBatteryHealth`; драйвер ставится с Gigabyte Control Center).
  Через тот же контроллер на GIGABYTE берутся температура CPU и GPU (`getCpuTemp`, `getGpuTemp1`) и обороты
  вентиляторов (`getRpm1…4`). Контроллер отвечает только администратору: пункт меню трея «Restart as
  administrator», а «Start with Windows», включённый от администратора, создаёт задачу Планировщика, которая
  запускает WinConky с повышенными правами при входе, без запроса UAC.
  Прошивки без учёта износа (например, GIGABYTE AORUS без этого драйвера) отдают
  заводскую ёмкость вместо реальной и 0 циклов: такие данные не показываются, строки здоровья батареи в теме нет.
  `winconky --sensors` показывает, что удалось прочитать и откуда;
- в Windows 11 24H2+ SSID и BSSID программам отдаются только с доступом к геолокации
  («Разрешить классическим приложениям доступ к местоположению»). Без него WinConky всё равно видит
  подключение: имя сети берёт у Windows (как на панели задач), сигнал — по RSSI, скорость — у адаптера;
- `${wireless_* wifi}`, `${addr}` и другие сетевые переменные принимают имена Windows («Wi-Fi», «Ethernet»)
  и Unix-имена (`en0`, `wlan0` → Wi-Fi, `eth0` → Ethernet);
- `${vol_* C:}`, `${fs_* C:}` — буквы дисков (`/` — системный диск); `${volumes}` перечисляет все диски;
- `${windows_version}` («Windows 11 24H2»), `${bluetooth_status}`, `${if_bluetooth}`, `${memcommit}`;
- GPU: `${gpu_name}`, `${gpu_mem}` / `${gpu_mem_total}` (видеопамять; у встроенного GPU — выделенная ему общая память),
  `${gpu_memperc}`, `${gpu_membar}`, `${gpu_count}`. Текстовые переменные принимают номер GPU: 0 — основной
  (дискретный на ноутбуке с двумя видеокартами), 1 — следующий: `${gpu_name 1}`, `${gpu 1}`, `${gputemp 1}`;
- `winconky --report` выводит всё, что отдаёт машина: адаптеры и сегменты видеопамяти, сырые данные батареи
  (IOCTL и WMI), ACPI-зоны, датчики LibreHardwareMonitor, состояние Wi-Fi. Сохранить в файл:
  `.\winconky.exe --report > report.txt`;
- `${exec}` выполняется через `cmd /C`, `${curl}` и внешний IP — через встроенный `curl.exe`.

Сборка: `cd windows && cargo build --release` на Windows; на macOS / Linux — `cargo build`
и `winconky -s shot.png` рисуют снимок на демо-метриках (для работы над темами).

## Тема Glass

![Glass](docs/glass.png)

[`themes/glass.conf`](themes/glass.conf) — минималистичная тема в стиле macOS. Панель из матового стекла,
шрифт San Francisco, у каждой подсистемы свой акцентный цвет. Значение становится красным, когда требует внимания: температура выше 85 °C (выше 70 °C — жёлтая),
CPU выше 80 %, память, swap или диск заполнены больше чем на 90 %, батарея ниже 20 %.

Что показывает тема:
- имя машины, версию macOS и время работы;
- CPU: график загрузки, температуру ядер, модель, частоту и load;
- GPU: загрузку и температуру; обороты вентилятора (или «stopped», когда он остановлен);
- память: занято / всего, App, Wired, swap;
- **все подключённые накопители** — внутренние, внешние, образы и сетевые, со свободным местом, как его считает Finder;
  **здоровье SSD** по NVMe SMART: остаток ресурса, температура, объём записи;
- сеть: график входящего трафика, скорости, объём за сессию, сигнал и скорость Wi-Fi, внешний IP;
- **статус AWDL** (AirDrop / Sidecar / Continuity): active, idle или off;
- батарею с оставшимся временем и **её здоровьем**: ёмкость от заводской, циклы, состояние;
- топ-3 процесса;
- **лимиты Claude**: две полоски, как в claude.ai → Настройки → Использование, — текущая 5-часовая сессия и неделя,
  с процентами и временем сброса; ниже токены за сегодня и за неделю;
- **календарь на месяц**: сегодняшний день выделен, выходные приглушены, **праздники Кипра** отмечены красным,
  частичные (только госсектор и банки: Пасхальный вторник, Сочельник) — жёлтым; под календарём — ближайший
  праздник и сколько до него дней. Язык и первый день недели берутся из системы,
  параметр `calendar_locale = 'en_GB'` переключает на английский.

```bash
cp themes/glass.conf ~/.config/conky/conky.conf     # или: macconky -c themes/glass.conf
```

## Конфиг

Где ищется конфиг (как у conky): `-c FILE` → `$XDG_CONFIG_HOME/conky/conky.conf` →
`~/.config/conky/conky.conf` → `~/.conkyrc` → встроенный (`macconky -C` выводит его).

Конфиг **перечитывается автоматически** при сохранении файла (а также по `kill -HUP` и
из меню в строке меню). Несколько виджетов — несколько процессов: `macconky -c a.conf & macconky -c b.conf &`.

Примеры лежат в [examples/](examples/): `classic.conf` — стандартный `conky.conf` из Linux-дистрибутива без изменений
(кроме `eth0`→`en0`), `clock.conf` — большие часы.

```lua
conky.config = {
    alignment = 'top_right', gap_x = 20, gap_y = 20,
    update_interval = 1,
    font = 'Menlo:size=11',
    own_window_argb_visual = true, own_window_argb_value = 160, own_window_colour = '000000',
}
conky.text = [[
${color grey}CPU:$color $cpu% ${cpubar 6}
${cpugraph cpu0 30 3B4252 88C0D0}
${color grey}RAM:$color $mem / $memmax ${alignr}$memperc%
${top name 1}${alignr}${top cpu 1}%
]]
```

### Поддерживаемые параметры `conky.config`

| Параметр | Значение |
|---|---|
| `alignment` | `top_left`/`tl`, `top_right`, `top_middle`, `bottom_*`, `middle_*`, `none` |
| `gap_x`, `gap_y`, `xinerama_head` | отступы от края экрана, номер монитора |
| `minimum_width`, `minimum_height`, `minimum_size`, `maximum_width` | размеры окна |
| `update_interval`, `total_run_times` | частота обновления, число обновлений до выхода |
| `font`, `font0`…`font9` | Xft-формат: `DejaVu Sans Mono:bold:size=10`; Linux-шрифты без замены на Mac подменяются на Menlo/Helvetica. Системные шрифты Mac: `System` (San Francisco с моноширинными цифрами), `System Mono`, `System Rounded`, `System Serif`. Также поддерживаются `weight=ultralight…black` и разрядка `kern=1.5` |
| `default_color`, `color0`…`color9` | `white`, `#ff8800`, `ff8800`, `grey50`, X11-имена |
| `draw_shades`, `default_shade_color`, `draw_outline`, `default_outline_color` | тень и обводка текста |
| `draw_borders`, `border_width`, `border_inner_margin`, `border_outer_margin`, `stippled_borders` | рамка |
| `draw_graph_borders`, `draw_bar_borders` | рамки графиков и полос |
| `default_bar_width/height`, `default_graph_width/height`, `default_gauge_width/height` | размеры по умолчанию |
| `own_window_transparent`, `own_window_argb_visual`, `own_window_argb_value`, `own_window_colour` | фон и прозрачность |
| `own_window_type`, `own_window_hints` | `desktop`/`below` — на уровне рабочего стола; `above`, `dock`, `panel` — поверх окон; `sticky` — на всех Spaces |
| `uppercase`, `short_units`, `pad_percents`, `format_human_readable` | форматирование |
| `cpu_avg_samples`, `net_avg_samples`, `diskio_avg_samples`, `top_cpu_separate`, `top_name_width`, `if_up_strictness` | как в conky |
| `out_to_x`, `out_to_console` | окно и/или вывод в stdout |
| `template0`…`template9` | шаблоны `${template0 arg1 arg2}` с подстановкой `\1`, `\2` |

Параметры только для macOS:

| Параметр | По умолчанию | |
|---|---|---|
| `macos_corner_radius` | `0` | скругление углов фона |
| `macos_blur`, `macos_blur_material` | `false`, `hud` | размытие обоев под окном (матовое стекло); материалы: `hud`, `popover`, `menu`, `sidebar`, `under`, `fullscreen` |
| `macos_appearance` | `dark` | `dark`, `light`, `auto` — оформление размытия |
| `macos_border_color` | цвет текста | цвет рамки при `draw_borders` |
| `macos_bar_radius`, `macos_bar_background` | `0`, нет | скругление полос и цвет подложки под ними |
| `macos_graph_style` | `bars` | `bars` (как в conky), `area` (сглаженная кривая с градиентом), `line` |
| `macos_graph_step` | `1` | пикселей на один замер графика |
| `macos_graph_background`, `macos_graph_radius` | нет, `0` | фон и скругление графиков |
| `macos_status_item` | `true` | иконка в строке меню (Показать/Скрыть, Перезагрузить, Редактировать, Выход) |
| `macos_click_through` | `true` | клики проходят сквозь окно; `false` — окно можно перетаскивать |
| `macos_all_spaces` | `true` | показывать на всех рабочих столах |
| `macos_window_alpha` | `1` | общая прозрачность окна |
| `macos_ignore_dock_menubar` | `false` | позиционировать от краёв экрана, а не от видимой области |

## Переменные

**Разметка:** `color [c]`, `color0`–`color9`, `font [spec]`, `font0`–`font9`, `goto x`, `offset x`, `voffset y`,
`alignr`, `alignc`, `hr [h]`, `stippled_hr`, `tab`, `shadecolor`, `outlinecolor`,
`image path [-p x,y] [-s WxH]`, `$$` — символ `$`.

**Условия:** `if_up iface`, `if_existing file [text]`, `if_running proc`, `if_match a == b` (также `!= < > <= >=`,
числа и `"строки"`), `if_empty`, `if_mounted`, `if_gw`, `if_updatenr N`, `if_battery`, `if_charging`, `else`, `endif`;
допускается вложенность.

**Система:** `time [fmt]`, `utime`, `tztime TZ fmt`, `uptime`, `uptime_short`, `nodename`, `nodename_short`, `sysname`,
`kernel`, `machine`, `macos_version`, `user_names`, `user_number`, `conky_version`, `loadavg [1|2|3]`, `loadgraph`,
`processes`, `running_processes`, `threads`.

**CPU:** `cpu [cpuN]`, `cpubar`, `cpugraph`, `cpugauge`, `cpu_model`, `cpu_count`, `freq`, `freq_g`.
`cpu0` — суммарная загрузка, `cpu1`… — отдельные ядра.

**Датчики (Mac):** `cputemp` — средняя температура ядер CPU (`cputemp max` и `cputemp_max` — самое горячее ядро),
`gputemp` / `gputemp_max` — температура GPU, `cputempbar`, `gputempbar`, `cputempgraph`, `gputempgraph`.
На Apple Silicon используются SMC-датчики ядер (`Tp*` для производительных, `Te*` для энергоэффективных) и GPU
(`Tg*`), на Intel — `TC0P` и `TG0P`. Конкретный датчик можно вывести через `temp ИМЯ|КЛЮЧ_SMC`, например `${temp Tp01}`.
`acpitemp` и `hwmon` — синонимы `cputemp`.
Вентиляторы: `fan [N]` (об/мин), `fan_perc [N]` (процент от максимума), `fan_min`, `fan_max`, `fanbar [h,w] N`,
`fan_count`, условие `if_fan [N]` (вентилятор крутится; Apple Silicon останавливает его в простое).
`macconky --sensors` выводит все датчики HID и SMC и данные вентиляторов.

**GPU (Mac):** `gpu`, `gpubar`, `gpugraph`, `gpugauge`, `gpu_mem`.

**Память:** `mem`, `memmax`, `memfree`, `memeasyfree`, `memperc`, `membar`, `memgraph`, `memgauge`, `cached`,
`buffers`, `memactive`, `meminactive`, `memwired`, `memcompressed`, `memapp`, `swap`, `swapmax`, `swapfree`,
`swapperc`, `swapbar`. «Использовано» считается как в Мониторе активности: App + Wired + Compressed.

**Диски:** `fs_used`, `fs_size`, `fs_free`, `fs_used_perc`, `fs_free_perc`, `fs_type`, `fs_bar [h,w] path`,
`fs_bar_free`, `diskio [disk0]`, `diskio_read`, `diskio_write`, `diskiograph`, `diskiograph_read`, `diskiograph_write`.

**Все накопители (Mac):** `${volumes N [internal,external,network,image]}` повторяет `templateN` для каждого
подключённого тома, подставляя `\1` — точку монтирования, `\2` — имя, `\3` — тип. Внутри шаблона доступны
`vol_name`, `vol_free`, `vol_size`, `vol_used`, `vol_perc`, `vol_free_perc`, `vol_kind`, `vol_type` и `vol_bar [h,w] path`.
Свободное место считается так же, как в Finder, вместе с очищаемым. `volume_count` — число томов.
Пример:

```lua
template9 = [[\2${alignr}${vol_free \1} free of ${vol_size \1}
${vol_bar 3 \1}]],
-- в conky.text:  ${volumes 9}
```

Сетевые тома без данных о ёмкости (например, WebDAV) выводятся со значением `n/a`. Тома опрашиваются в фоне,
поэтому зависшая сетевая шара не подвесит виджет.

**Состояние линка и AWDL (Mac):** `awdl_status` — `active` / `inactive` / `off` для `awdl0`
(через этот интерфейс работают AirDrop, Sidecar, Universal Control и Continuity). `link_status iface` — то же для
любого интерфейса. Условия: `if_awdl` (AWDL включён), `if_link iface` (есть линк).

**Внешний IP:** `public_ip [минуты]` (синоним `external_ip`) и `public_ip6`. Адрес запрашивается по HTTPS у
api.ipify.org раз в N минут (по умолчанию 10) и сразу после смены сети. До первого ответа выводится `…`.
Условие `if_public_ip` — есть выход в интернет. Сервис можно заменить параметрами `public_ip_url` и
`public_ip6_url` в `conky.config`. Этот сервис видит ваш IP.

**Сеть:** `downspeed`, `upspeed`, `downspeedf`, `upspeedf`, `totaldown`, `totalup`, `downspeedgraph`, `upspeedgraph`,
`addr`, `addrs`, `v6addrs`, `gw_ip`, `gw_iface`, `wireless_essid`, `wireless_ap`, `wireless_bitrate`,
`wireless_channel`, `wireless_link_qual`, `wireless_link_qual_perc`, `wireless_link_bar`, `wireless_rssi`.
На Mac интерфейсы называются `en0`, `en1`…; без аргумента берётся интерфейс маршрута по умолчанию.

**Батарея:** `battery`, `battery_short`, `battery_percent`, `battery_time`, `battery_status`, `battery_bar`, `acpiacadapter`.
Здоровье (Mac): `battery_health` — ёмкость от заводской в %, `battery_health_bar`, `battery_cycles`, `battery_cycles_max`
(расчётное число циклов), `battery_capacity` / `battery_design_capacity` в мАч, `battery_condition` (`Normal` или
`Service Recommended`).

**Здоровье SSD (Mac, NVMe SMART, без root):** `ssd_health` (100 − износ, %), `ssd_wear`, `ssd_health_bar`, `ssd_spare`,
`ssd_temp`, `ssd_written`, `ssd_read`, `ssd_power_on`, `ssd_power_on_hours`, `ssd_power_cycles`, `ssd_unsafe_shutdowns`,
`ssd_media_errors`, `ssd_model`, `ssd_status` (`OK` / `Warning`). Необязательный аргумент — номер NVMe-диска (0 — внутренний).

**Календарь (Mac):** `calendar [-t] [-l locale] [-w ширина]` выводит сетку текущего месяца, `calendar_title [-u]` —
«Декабрь 2026», `ldate [шаблон ICU]` — дату на языке системы (`${ldate EEEE, d MMMM}` → «суббота, 5 декабря»).
Настройки: `calendar_locale`, `calendar_first_weekday` (1 — воскресенье, 2 — понедельник), `calendar_header_color`,
`calendar_weekend_color`, `calendar_today_color`, `calendar_today_background`, `calendar_row_spacing`.

**Праздники (Mac):** `calendar_holidays = 'CY'` отмечает в календаре государственные праздники Кипра (переходящие —
Чистый понедельник, Страстная пятница, Пасха, Катаклизмос — считаются от православной Пасхи на любой год).
Цвета: `calendar_holiday_color`, `calendar_partial_holiday_color` (для дней, когда отдыхают только госсектор и банки).
Свои даты — `calendar_holidays_file = '~/.config/conky/holidays.txt'`, по одной на строку:
`2026-12-31 Корпоратив` (одна дата), `03-08 Восьмое марта` (каждый год), `~` в начале строки — частичный праздник.
Переменные: `holiday_today`, `holiday_next`, `holiday_next_date [шаблон ICU]`, `holiday_next_days`;
условия `if_holiday` (сегодня праздник) и `if_holiday_soon N` (праздник в ближайшие N дней). Названия выводятся
на языке календаря (русский, греческий, иначе английский).

**Claude Code (Mac):** статистика из локальных логов `~/.claude/projects/**/*.jsonl` (а также `~/.config/claude/projects`
и `$CLAUDE_CONFIG_DIR`). Учётные данные и сеть не используются, поэтому проценты лимитов — это оценка: расход
переводится во «взвешенные токены» так, как тратится лимит тарифа (вывод ×5, запись в кэш ×1,25, чтение кэша ×0,1,
Sonnet ×0,6, Haiku ×0,2 к Opus), и делится на лимит из конфига. Лимиты один раз калибруются по окну
claude.ai → Настройки → Использование: взвешенный расход (при лимите 1 его показывает `${claude_session_perc}` / 100)
делится на показанный там процент.

- `claude_session_limit`, `claude_week_limit`, `claude_day_limit` — лимиты во взвешенных токенах; без них проценты
  считаются от самой загруженной сессии, недели или дня за последние 35 дней.
- `claude_week_reset = 'Wed 04:00'` — момент недельного сброса (местное время); без него неделя — сегодня плюс шесть
  предыдущих дней.
- Сессия (5 часов от первого сообщения): `claude_session_perc`, `claude_session_bar`, `claude_session_tokens`,
  `claude_session_reset` (сколько осталось), `claude_session_reset_time [strftime]`, `claude_session_max`; то же под
  старыми именами `claude_block_*`, плюс `claude_block_output`, `claude_block_messages`, `claude_burn_rate`.
- Неделя: `claude_week_perc`, `claude_week_bar`, `claude_week_tokens`, `claude_week_messages`, `claude_week_max`,
  `claude_week_reset`, `claude_week_reset_time [strftime]` (по умолчанию `%a %H:%M`).
- День: `claude_today_perc`, `claude_today_bar`, `claude_today_tokens`, `claude_today_messages`, `claude_today_max`,
  `claude_today_reset` (до полуночи).
- `claude_model` («Opus 5.5»); условия `if_claude` (логи найдены), `if_claude_active` (сессия открыта).

Использование claude.ai в браузере и на телефоне в локальные логи не попадает, поэтому, если вы активно там
работаете, проценты виджета будут ниже настоящих.

**Процессы:** `top`, `top_mem`, `top_time` с полями `name`, `pid`, `cpu`, `mem`, `mem_res`, `mem_vsize`, `time`, `uid`, `user`.

**Команды и файлы:** `exec`, `execi`, `texeci`, `execp`, `execpi`, `execbar`, `execibar`, `execgraph`, `execigraph`,
`execgauge`, `execigauge`, `pre_exec`, `cat`, `catp`, `head`, `tail`, `lines`, `words`, `curl url [минуты]`.

**Текст:** `scroll [left|right|wait] len [step] text`, `lowercase`, `uppercase`, `format_time`.

Аргументы графиков такие же, как в conky: `${cpugraph cpu1 высота,ширина цвет1 цвет2 масштаб -t -l}`.
`-t` включает температурный градиент, `-l` — логарифмическую шкалу. Ширина 0 растягивает график до правого края.

Неизвестные переменные выводятся как есть (`${foo}`), так же как в conky.

## Командная строка

```
macconky [-c FILE] [-a ALIGN] [-x X] [-y Y] [-t TEXT] [-u SECS] [-i COUNT] [-p SECS] [-q] [-o]
         [-C] [-s FILE.png [--snapshot-bg COLOR]] [--sensors] [-v] [-h]
```

`-o` выводит текст в консоль вместо окна: полосы рисуются как `#####_____`. `-s` рендерит виджет в PNG.
С `--snapshot-samples 60` перед рендером собирается 60 замеров, чтобы графики на картинке были заполнены.

## Отличия от conky на Linux

- **Lua-скрипты** (`lua_load`, `${lua …}`, cairo) не поддерживаются: встроенного интерпретатора Lua нет.
  Конфиг разбирается встроенным парсером подмножества Lua: таблица `conky.config`, строка `conky.text`,
  конкатенация `..` и `local`-строки. Для своих данных используйте `${execi}` / `${execpi}`.
- **Частота CPU на Apple Silicon:** без root текущую частоту не узнать, поэтому `${freq}` показывает максимальную
  частоту P-ядер из таблицы DVFS. На Intel выводится `hw.cpufrequency`.
- **`${wireless_essid}`:** начиная с macOS 14 имя сети Wi-Fi доступно только приложениям с доступом к геопозиции,
  иначе выводится `N/A`. Остальные `wireless_*` работают.
- `buffers`, `memdirty`, `top_io` и счётчики Linux-специфичных подсистем (MPD, nvidia, apcupsd, IBM…) выводят 0 или `N/A`.
- Процессы берутся из `/bin/ps` (у него setuid root, поэтому видны все процессы). CPU% в `top` считается по разнице
  процессорного времени между обновлениями, как в conky. Чтобы не нагружать систему, список обновляется раз в 2 секунды,
  тома — раз в 30 секунд и сразу при подключении или отключении диска, RSSI Wi-Fi — раз в 3 секунды.

## Устройство

```
Sources/CSensors/       C: датчики температуры IOHID, SMC (вентиляторы, температуры на Intel)
Sources/MacConky/
  Config.swift          парсер Lua/legacy конфигов, цвета, шрифты
  Metrics.swift         сбор метрик: mach, sysctl, IOKit, IOPowerSources, CoreWLAN, ps
  Template.swift        разбор conky.text: ${…}, if/else/endif, шаблоны
  Evaluator.swift       реализация переменных → список элементов (текст, бары, графики…)
  Holidays.swift        праздники Кипра (православная Пасха) и пользовательский файл праздников
  ClaudeUsage.swift     расход токенов Claude Code по локальным логам, 5-часовые окна
  Renderer.swift        вёрстка (goto/alignr/voffset…) и отрисовка
  main.swift            CLI, окно на уровне рабочего стола, меню, автоперезагрузка, снапшоты
```

## Лицензия

[MIT](LICENSE).
