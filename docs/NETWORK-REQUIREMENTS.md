# Network requirements

## Connections Sentravue makes

All connections are **outbound from the Sentravue workstation** to devices.
Sentravue does not accept connections from the network.

| Purpose | Protocol / port (device side) | Notes |
|---|---|---|
| Live video | RTSP, TCP 554 (configurable per device) | RTP is carried inside the RTSP TCP connection by default |
| Live video, UDP transport (optional) | RTSP TCP 554 + RTP/RTCP on UDP ports chosen by the device and workstation | Only on the same LAN; needs inbound UDP allowed to the workstation |
| ONVIF device, media, PTZ | HTTP, TCP 80 (configurable; HTTPS 443 optional) | SOAP |
| ONVIF discovery | UDP 3702 multicast 239.255.255.250 | Local segment only; multicast does not cross VLANs/routers |
| Device health check | TCP connect to the RTSP port (HTTP port for ONVIF devices) | Every 30 s by default (configurable) |
| Range scan (when run by an administrator) | TCP connect to 80, 443, 554, 8000, 8080, 37777 | Only inside authorised private networks |

Local only:

| Purpose | Address | Notes |
|---|---|---|
| Media plane between engine and UI | 127.0.0.1, random TCP port | Loopback only; ticket-protected; no firewall rule needed |

Sentravue makes no connection to the internet. (On Windows 10 without the
WebView2 runtime, the installer's Microsoft bootstrapper downloads it from
Microsoft once.)

## Firewall rules

On firewalls between the workstation VLAN and camera VLANs, allow from the
workstation(s) to the devices:

- TCP 554 (or each device's RTSP port)
- TCP 80 / 443 (or each device's ONVIF HTTP port) — only needed for ONVIF
  probing and PTZ

Windows Defender Firewall: no inbound rule is required with the default
TCP transport. Windows may prompt for network access the first time ONVIF
discovery or UDP transport is used.

## VLANs and subnets

- Keep cameras and recorders on dedicated VLANs with no internet access.
- The workstation needs a route to each camera subnet. Multiple subnets
  and VLANs are supported; each device is addressed individually.
- ONVIF discovery only finds devices on the workstation's own segment. For
  other subnets, add devices by address, or authorise the subnet in
  Settings → Network and use "Scan range".
- Which network interface is used is decided by Windows routing. Selecting
  an interface inside Sentravue is not implemented.

## Bandwidth planning

Bandwidth is set by the cameras, not by Sentravue: roughly the sum of the
bitrates of the streams on screen. Grids larger than the configured
threshold use sub streams (typically 0.25–1 Mbps each); a maximised camera
uses its main stream (typically 2–8 Mbps for 1080p–4K H.264/H.265). One
connection is made per camera stream regardless of how many tiles show it.
Measured bitrate per stream is shown in Settings → Diagnostics.

## Remote access

Use the organisation's VPN to place the remote workstation on a network
that can reach the camera VLANs, then use Sentravue normally. Do not forward
RTSP, HTTP or SDK ports of cameras or recorders to the internet, and do
not use manufacturer cloud/P2P relays for this purpose. Sentravue has no
built-in remote server or web client.

## Scanning policy

Range scanning is a privileged operation:

- requires the "Run device discovery" permission;
- runs only inside networks listed in Settings → Network, which requires
  the settings permission to change and accepts only private address space
  (10/8, 172.16/12, 192.168/16, link-local) in blocks of /16 or smaller;
- is limited to a /16 per scan and 128 simultaneous connection attempts;
- every scan, and every refused scan, is written to the audit log.

Obtain permission from the network owner before authorising a range.
