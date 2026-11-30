# SmartPSS → Sentravue: desk guide

One page for operators who know SmartPSS. Left: what you did in SmartPSS.
Right: the same thing in Sentravue. All keyboard shortcuts are listed under
the **?** (Help) button in the top bar.

## Getting around

| In SmartPSS | In Sentravue |
| --- | --- |
| Tabs across the top (Live View, Playback, Devices) | Sidebar on the left: **Live View**, **Playback**, **Devices** (same names) |
| Search box for devices | **Ctrl+K** (or the search box at the top): type a camera name, recorder name or IP, e.g. `150.52` |
| Settings gear | **Settings** at the bottom of the sidebar (record schedule and storage are here, as in SmartPSS) |
| Lock / log out | Lock icon at the top right, or **Ctrl+L**; your initials → Sign out |

## Live View

| In SmartPSS | In Sentravue |
| --- | --- |
| Device tree on the left, recorders listed by IP | Camera list on the left. **By recorder** lists each NVR / DVR with its cameras. Tag icon → **IP address only** shows them exactly as SmartPSS |
| — | **By place** groups cameras by block, hostel, gate… (Devices → Organise cameras) |
| Drag a camera onto a window | Same: drag a camera onto a tile |
| Double-click a camera | Same: double-click adds it to the selected tile |
| Double-click a window to enlarge | Same: double-click a tile; **Esc** returns to the grid |
| Drag one window onto another | Same: swaps the two cameras |
| Right-click a window | Same: snapshot, record now, open in Playback, main / sub stream, PTZ, remove |
| Split buttons at the bottom right (1, 4, 9, 16…) | Same place, bottom right: 1 · 4 · 9 · 16 · 25 · 36 · 64, pencil = custom rows × columns |
| Full screen button | Bottom right, or **F** |
| **View** list: saved views | **Views** under the camera list. **+** builds a new view: name, rows × columns, tick the cameras, drag to order, Save |
| Open a view on the TV | Click the view. For a TV or guard-room PC: right-click the view → **Open automatically in full screen**, and tick "Sign in automatically on this computer" when signing in |

## Playback

| In SmartPSS | In Sentravue |
| --- | --- |
| Pick the channel(s) and the date | Left panel: **Start / End date and time** (or Today, Yesterday, Last hour, Last 7 days), tick the cameras, **Search** |
| Recordings on the NVR | **Source: Recorders (NVR / DVR)** (the default). Green bar = recorded, amber = event / motion |
| Click the time bar | Same: click the bar to play from that time |
| Download a clip | **Export clip** (up to 4 hours). Progress under **Exports** at the top right of Playback; it copies at about real time |
| Speed, frame by frame | Available for recordings made by Sentravue (**Source: This computer**). Not yet for recorder playback |

## Devices

| In SmartPSS | In Sentravue |
| --- | --- |
| Devices tab: list with IP, type, model, port, channels, status, SN | **Devices**: same columns. Port shows HTTP / RTSP (Sentravue does not use the 37777 SDK port) |
| Manual Add | **Add device** → Manual Add. Choose the place under **Location**. **Test connection** before adding. Channels are read automatically |
| Import (from a file) | **Import** → Batch Import: choose the SmartPSS export (.xml) and type the recorders' password (it is never read from the file) |
| Auto Search | **Auto Search**. For the 192.0.2.x recorders use **Scan range** (the network must be authorised once in Settings → Network) |
| Offline device | The status shows the reason, e.g. "no response (timed out)". "Login rejected" shows **Edit credentials** (key icon) |
| Device time | **Sync time** sets the recorders' clocks or points them at an NTP server |

## Events, users, recording

| In SmartPSS | In Sentravue |
| --- | --- |
| Event centre | **Events & Alerts** (bell at the top shows unacknowledged events) |
| User manager | **Users**. **Add restricted user** gives one person only chosen cameras, e.g. live view only |
| Record plan, storage | **Settings → Record schedule**, **Storage**, **Recorded files** |

During the changeover SmartPSS and Sentravue can run side by side. If a
recorder refuses streams, too many viewers are connected to it at once;
close the camera in one of the two programs.
