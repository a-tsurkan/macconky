let appVersion = "1.1.0"
let buildDate = "2026-12-05"

/// Used when no config file exists. Also printed by `macconky -C`.
let defaultConfig = #"""
-- MacConky configuration (conky 1.10+ Lua syntax)
-- Docs: README.md · Reload happens automatically when this file is saved.

conky.config = {
    alignment = 'top_right',
    gap_x = 24,
    gap_y = 24,
    minimum_width = 320,
    maximum_width = 320,
    update_interval = 1.0,
    cpu_avg_samples = 2,
    net_avg_samples = 2,

    font = 'Menlo:size=11',
    default_color = 'D8DEE9',
    default_shade_color = '000000',
    draw_shades = false,
    draw_outline = false,
    draw_borders = false,
    draw_graph_borders = true,
    uppercase = false,
    short_units = false,

    own_window = true,
    own_window_type = 'desktop',
    own_window_hints = 'undecorated,below,sticky,skip_taskbar,skip_pager',
    own_window_transparent = false,
    own_window_argb_visual = true,
    own_window_argb_value = 170,
    own_window_colour = '11151C',
    border_inner_margin = 14,
    macos_corner_radius = 14,      -- macOS extra: rounded window

    color1 = '88C0D0',
    color2 = 'EBCB8B',
    color3 = '4C566A',
    color4 = '7B8494',
}

conky.text = [[
${font Menlo:bold:size=16}${color1}${nodename_short}${font}${alignr}${color4}${voffset -2}${macos_version}
${color4}${cpu_model}${alignr}Darwin ${kernel} ${machine}
${color4}Uptime ${color}${uptime_short}${alignr}${color4}Load ${color}${loadavg}
${voffset 6}${color2}CPU ${color3}${hr 1}
${color4}Usage ${color}${cpu}%${goto 120}${color4}Temp ${color}${cputemp}°C${alignr}${color4}Procs ${color}${processes}
${color1}${cpugraph cpu0 34 3B4A5A 88C0D0}
${color4}GPU ${color}${gpu}%${goto 120}${color1}${gpubar 6}
${voffset 6}${color2}MEMORY ${color3}${hr 1}
${color4}RAM  ${color}${mem} / ${memmax}${alignr}${memperc}%
${color1}${membar 6}
${color4}Swap ${color}${swap} / ${swapmax}${alignr}${swapperc}%
${color1}${swapbar 6}
${voffset 6}${color2}DISK ${color3}${hr 1}
${color4}/    ${color}${fs_used /} / ${fs_size /}${alignr}${fs_used_perc /}%
${color1}${fs_bar 6 /}
${color4}Read ${color}${diskio_read}${goto 160}${color4}Write ${color}${diskio_write}
${color1}${diskiograph_read 24,140 3B4A5A A3BE8C}${alignr}${diskiograph_write 24,140 3B4A5A D08770}
${voffset 6}${color2}NETWORK ${color3}${hr 1}
${if_up en0}${color4}IP   ${color}${addr en0}${alignr}${color4}GW ${color}${gw_ip}
${color4}Down ${color}${downspeed en0}${goto 160}${color4}Up ${color}${upspeed en0}
${color1}${downspeedgraph en0 24,140 3B4A5A A3BE8C}${alignr}${upspeedgraph en0 24,140 3B4A5A BF616A}
${color4}Total ${color}${totaldown en0}${goto 160}${color4}Total ${color}${totalup en0}${else}${color4}en0 is down${endif}
${if_battery}${voffset 6}${color2}BATTERY ${color3}${hr 1}
${color4}${battery_status} ${color}${battery_percent}%${alignr}${battery_time}
${color1}${battery_bar 6}${endif}
${voffset 6}${color2}TOP CPU ${color3}${hr 1}
${color4}Name${goto 150}PID${alignr}CPU%   MEM%
${color}${top name 1}${goto 140}${top pid 1}${alignr}${top cpu 1} ${top mem 1}
${color}${top name 2}${goto 140}${top pid 2}${alignr}${top cpu 2} ${top mem 2}
${color}${top name 3}${goto 140}${top pid 3}${alignr}${top cpu 3} ${top mem 3}
${color}${top name 4}${goto 140}${top pid 4}${alignr}${top cpu 4} ${top mem 4}
${color}${top name 5}${goto 140}${top pid 5}${alignr}${top cpu 5} ${top mem 5}
${voffset 6}${color2}TOP MEMORY ${color3}${hr 1}
${color}${top_mem name 1}${goto 140}${top_mem pid 1}${alignr}${top_mem mem_res 1}
${color}${top_mem name 2}${goto 140}${top_mem pid 2}${alignr}${top_mem mem_res 2}
${color}${top_mem name 3}${goto 140}${top_mem pid 3}${alignr}${top_mem mem_res 3}
${voffset 4}${color3}${alignc}${time %A, %d %B %Y  %H:%M:%S}
]]
"""#
