# Clock for Mochi

All-in-one clock, stopwatch, and timer plugin for [Mochi](https://github.com/DavidutzDev/mochi).

Created by [Xonex5](https://github.com/Xonex5).

## Features

- Clock: Real-time clock display with seconds, full date, day progress tracking, and selectable world clocks (Los Angeles, New York, London, Paris, Dubai, Singapore, Tokyo, Sydney).
- Stopwatch: Precise timer with tenth-of-a-second resolution, split laps, run history, and clipboard export via `wl-copy`.
- Multi-timers: Simultaneous countdown timers with optional labels, progress indicators, and individual controls.
- Natural duration input: Intuitive syntax such as `5m`, `90s`, `1h 30m`, `10:00`, or `15m Tea`.
- Alarm volume control: Adjustable volume from 0 to 100%, preview button, and custom sound file support.
- Media sync: Automatically pauses active media playback when a timer completes.
- Launcher provider: Quick timer creation and stopwatch controls with `:t <duration> [label]`.
- Global keybindings: Control stopwatch in any application or game via Hyprland shortcuts.
## Installation

Clone into your Mochi plugins directory:

```sh
git clone https://github.com/Xonex5/mochi-clock.git ~/.config/mochi/plugins/clock
```

In `~/.config/mochi/plugins.toml`:

```toml
[plugins.chrono]
source = "path:plugins/clock"
```

In `~/.config/mochi/config.toml`, add `"chrono"` to `modules`:

```toml
modules = [
    # ...
    "chrono",
]
```

Then reload Mochi:

```sh
mochi reload
```

## Global keybindings

On Wayland, global shortcuts are handled by your window manager or compositor by calling Mochi's IPC. You can bind any keys you prefer:

### Hyprland (`~/.config/hypr/hyprland.conf`)

```ini
bind = SUPER, K, exec, mochi ipc chrono stopwatch_pause
bind = SUPER SHIFT, K, exec, mochi ipc chrono stopwatch_lap
bind = SUPER CTRL, R, exec, mochi ipc chrono stopwatch_reset
```

### Sway / i3 (`~/.config/sway/config`)

```ini
bindsym $mod+k exec mochi ipc chrono stopwatch_pause
bindsym $mod+Shift+k exec mochi ipc chrono stopwatch_lap
bindsym $mod+Ctrl+r exec mochi ipc chrono stopwatch_reset
```

### Niri (`~/.config/niri/config.kdl`)

```kdl
Mod+K { spawn "mochi" "ipc" "chrono" "stopwatch_pause"; }
Mod+Shift+K { spawn "mochi" "ipc" "chrono" "stopwatch_lap"; }
Mod+Ctrl+R { spawn "mochi" "ipc" "chrono" "stopwatch_reset"; }
```

### River (`~/.config/river/init`)

```sh
riverctl map normal Mod4 K spawn "mochi ipc chrono stopwatch_pause"
riverctl map normal Mod4+Shift K spawn "mochi ipc chrono stopwatch_lap"
riverctl map normal Mod4+Control R spawn "mochi ipc chrono stopwatch_reset"
```

### GNOME / KDE / Other Desktops

Configure custom shortcuts in system settings to run:
- Start / Pause: `mochi ipc chrono stopwatch_pause`
- Record Lap: `mochi ipc chrono stopwatch_lap`
- Reset: `mochi ipc chrono stopwatch_reset`

### Displaying shortcuts in Mochi

To show the Global column in the stopwatch card, add to `~/.config/mochi/config.toml`:

```toml
[module.chrono]
show_global_shortcuts = true
# Optional custom key labels:
# global_key_pause = "Super+K"
# global_key_lap = "Super+Shift+K"
# global_key_reset = "Super+Ctrl+R"
```

## Launcher commands

Type `:t` into Mochi launcher:

- `:t 10m Pizza`: Starts a 10-minute timer labeled Pizza
- `:t 25m`: Starts a 25-minute timer
- `:t sw`: Toggles stopwatch

## IPC commands

Run actions with `mochi ipc chrono`:

```sh
# Status
mochi ipc chrono status

# Mode switch (clock, stopwatch, timer)
mochi ipc chrono mode timer

# Multi-timers
mochi ipc chrono timer_start "10m" "Pizza"
mochi ipc chrono timer_start "25m"
mochi ipc chrono timer_pause
mochi ipc chrono timer_pause "t1"
mochi ipc chrono timer_add "5m"
mochi ipc chrono timer_stop
mochi ipc chrono timer_stop "t1"

# Alarm volume (0 to 100)
mochi ipc chrono timer_volume 75
mochi ipc chrono timer_test_sound

# Stopwatch
mochi ipc chrono stopwatch_start
mochi ipc chrono stopwatch_pause
mochi ipc chrono stopwatch_lap
mochi ipc chrono stopwatch_export
mochi ipc chrono stopwatch_reset
```

## Configuration

In `~/.config/mochi/config.toml`:

```toml
[module.chrono]
default_timer_minutes = 5
clock_format = "%H:%M:%S"
clock_24h = true
area = "CenterRight"
timer_bubble = true
stopwatch_bubble = true
sound = true
alarm_volume = 80
pause_media = true
# sound_file = "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga"
```
