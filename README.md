# Clock for Mochi

All-in-one clock, stopwatch, and timer plugin for [Mochi](https://github.com/DavidutzDev/mochi).

Created by [Xonex5](https://github.com/Xonex5).

## Features

- Clock: local time and date in your `clock_format`, a 12h/24h switch that starts on `clock_24h`, and world clocks for any of 61 cities (Paris, Tokyo and New York at first), each with its time difference, day or night, and whether it's already tomorrow there.
- Stopwatch: tenth-of-a-second display, laps with splits, the last five runs, and an export that copies through Mochi's clipboard module, or `wl-copy` when that module isn't enabled.
- Multi-timers: several countdowns at once, each with an optional label, its own ring and controls. The bubble and the card follow the timer you last paused, resumed or extended.
- Duration input: `5m`, `5min`, `90s`, `90sec`, `1h30m`, `1h 30m`, `1h30`, `1.5h`, `10 min`, `10:00` or `1:30:00`, then an optional label, as in `15m Tea`. A number alone counts in minutes. Timers run 99 hours at most.
- Alarm volume: a 0 to 100% slider with a Test button, and a custom sound file.
- Media sync: pauses playing media when a timer ends.
- Launcher provider: start timers and drive the stopwatch with `:t <duration> [label]`.
- Global keybindings: drive the stopwatch from any app or game through your compositor's shortcuts; the setup dialog writes the binds for Hyprland, Sway, niri and river from your `global_key_*` settings.
- Kept across restarts: the world clocks you picked, the alarm volume and the stopwatch history live in the plugin's session directory, `$XDG_RUNTIME_DIR/mochi/session/chrono`. They survive a mochid restart, not a reboot.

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

### Niri (`~/.config/niri/config.kdl`, inside `binds { }`)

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

To show the Global column in the stopwatch card, add to `~/.config/mochi/config.toml`. The keys you set there also go into the binds the setup dialog writes for you:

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

# Multi-timers. Without an id, pause, add and stop act on the active
# timer, the one the bubble shows; an unknown id is an error.
mochi ipc chrono timer_start "10m" "Pizza"
mochi ipc chrono timer_start "1h30 Bread"
mochi ipc chrono timer_start           # default_timer_minutes
mochi ipc chrono timer_pause
mochi ipc chrono timer_pause "t1"
mochi ipc chrono timer_add "5m"
mochi ipc chrono timer_add "30s" "t1"
mochi ipc chrono timer_stop
mochi ipc chrono timer_stop "t1"
mochi ipc chrono timer_stop_all

# Alarm volume (0 to 100)
mochi ipc chrono timer_volume 75
mochi ipc chrono timer_test_sound

# Stopwatch
mochi ipc chrono stopwatch_start
mochi ipc chrono stopwatch_pause
mochi ipc chrono stopwatch_lap
mochi ipc chrono stopwatch_export        # laps, or the run history, to the clipboard
mochi ipc chrono stopwatch_reset
mochi ipc chrono stopwatch_clear_history

# World clocks, by city id
mochi ipc chrono clock_add_city mumbai
mochi ipc chrono clock_remove_city paris

# Copy any text to the clipboard
mochi ipc chrono copy "mochi ipc chrono stopwatch_lap"
```

City ids: `new_york`, `los_angeles`, `chicago`, `san_francisco`, `toronto`, `vancouver`, `montreal`, `mexico_city`, `sao_paulo`, `buenos_aires`, `santiago`, `bogota`, `lima`, `london`, `paris`, `berlin`, `rome`, `madrid`, `amsterdam`, `brussels`, `zurich`, `vienna`, `stockholm`, `oslo`, `copenhagen`, `helsinki`, `warsaw`, `prague`, `athens`, `dublin`, `lisbon`, `istanbul`, `kyiv`, `moscow`, `tokyo`, `seoul`, `beijing`, `hong_kong`, `taipei`, `singapore`, `bangkok`, `hanoi`, `jakarta`, `kuala_lumpur`, `manila`, `mumbai`, `dubai`, `doha`, `riyadh`, `jerusalem`, `cairo`, `johannesburg`, `casablanca`, `nairobi`, `lagos`, `sydney`, `melbourne`, `brisbane`, `perth`, `auckland`, `honolulu`.

## Configuration

In `~/.config/mochi/config.toml`:

```toml
[module.chrono]
default_timer_minutes = 5
# Fields: %H %I %k %l %M %S, %p (AM/PM), %P (am/pm), %%; %-H %-I %-M %-S drop the zero.
clock_format = "%H:%M:%S"
# Where the 12h/24h switch starts; it swaps the hours in clock_format and keeps the rest.
clock_24h = true
area = "CenterRight"
timer_bubble = true
stopwatch_bubble = true
sound = true
# The volume before you first move the slider; after that, the slider's value is kept.
alarm_volume = 80
pause_media = true
# sound_file = "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga"
show_global_shortcuts = false
# global_key_pause = "Super+K"
# global_key_lap = "Super+Shift+K"
# global_key_reset = "Super+Ctrl+R"
```

`settings.toml` in this repository describes each setting.
