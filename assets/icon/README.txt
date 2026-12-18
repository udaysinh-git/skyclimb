skyclimb icon: Say-point (a pointer with sound arcs behind it)

Colours (from the pill tokens, spec 4.3): plate #1C1C1F with a #3A3A42 edge, pointer #EDEDEF,
arcs #F2594B. Plate-less colour glyph: pointer #3E8BF0, arc #F2594B. Tray glyph: white
#FFFFFF on dark taskbars, #1B1B1F on light ones; listening uses #F2594B (dark) or #D93A2B
(light), needs you uses #E3A43A (dark) or #B87A12 (light).

Each small size is drawn on its own grid (16, 20, 24, 32) rather than scaled down. Sizes up
to 24 px show one arc so the mark does not read as the Wi-Fi or volume icon; 32 px and up
show two. At 16 px the arc is drawn in whole pixels.

FILES

skyclimb.ico
    Application icon for the .exe and the settings window. Frames 16, 20, 24, 32, 40, 48,
    64, 256, each from the artwork for that size.
skyclimb-1024.png
    1024 px app icon for the README.
social-preview-dark.png, social-preview-light.png
    1280x640 repository social preview: the mark and the word "skyclimb" in Segoe UI
    Variable Display Semibold.

tray/tray-<state>-<dark|light>.ico
    Notification area icons, frames 16, 20, 24, 32. Pick dark or light from the taskbar
    theme (SystemUsesLightTheme). States:
      listening   coral arc (transcribing)
      asleep      hollow pointer, no arc (wake phrase only)
      mic off     pointer and arc with a slash
      working     small dot in place of the arc
      needs you   amber dot in place of the arc
      stopped     square in place of the arc

svg/app-<grid>.svg        app icon artwork for grids 16, 20, 24, 32, 256 (256 is used for 40 px and up)
svg/color-<grid>.svg      plate-less colour glyph
svg/mono-<grid>.svg       single-colour glyph, fill #000000 to replace at runtime
svg/tray/<state>-<dark|light>-<grid>.svg   sources for every tray frame

png/app-<px>.png          app icon at 16, 20, 24, 32, 40, 48, 64, 128, 256 px
png/color-<px>.png        plate-less colour glyph, same sizes
png/mono-white-<px>.png   single-colour glyph for dark backgrounds
png/mono-black-<px>.png   single-colour glyph for light backgrounds
png/tray/<state>-<dark|light>-<px>.png   tray frames at 16, 20, 24, 32 px

Rebuild: E:\tmp\skyclimb-icon\venv\Scripts\python.exe -I E:\tmp\skyclimb-icon\scripts\sp_final.py
Geometry lives in scripts\sp.py (table G for glyph grids, PLATE for the small app icons).
