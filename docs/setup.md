# Setup guide

Plan about half an hour, most of it waiting.

Download the zip from the [Releases page](../../../releases) and unpack it to a folder where it can stay. Commands for the PC go in PowerShell, in that folder. Replace `YOURNAME` with the username you choose for the Pi.

## 1. Prepare the card

1. Install [Raspberry Pi Imager](https://www.raspberrypi.com/software/) and insert the microSD card. Everything on it will be erased.
2. Device: **Raspberry Pi 4**.
3. OS: **Raspberry Pi OS (other)**, then **Raspberry Pi OS Lite (64-bit)**.
4. Choose your card.
5. Customisation:
   - Hostname: `nightwire`
   - Localisation: your city, which also sets the Wi-Fi region
   - User: a lowercase name and a password you'll remember
   - Wi-Fi: your network's name and password
   - Remote access: turn on **SSH**, with password authentication
6. If you see a **USB gadget mode** switch, leave it **off**. It turns the Pi into a USB network adapter, which takes the port Nightwire needs.
7. Write the card and put it in the Pi.

## 2. Set up the Pi

Power the Pi from a 5 V, 3 A USB-C charger and wait about three minutes. Then copy the installer over and connect:

```
scp -r pi YOURNAME@nightwire.local:
ssh YOURNAME@nightwire.local
```

Type `yes` the first time. If the name isn't found, use the Pi's IP address from your router's device list.

On the Pi:

```
sudo bash pi/install.sh && sudo reboot
```

This downloads a compiler and builds everything, so it takes several minutes.

## 3. Set up the PC

1. Right-click `allow-firewall.bat` and choose **Run as administrator**.
2. Double-click `start-nightwire.bat`. A microphone icon appears next to the clock, maybe behind the **^** arrow.

Windows may warn about an unknown publisher, because the app isn't signed. If you'd rather build it yourself, clone the repository, install [Rust](https://rustup.rs) (accept the Visual Studio C++ Build Tools if it offers them) and run `pc\build.bat` before these two steps.

From then on it starts with Windows. You can turn that off in its menu.

If Windows blocks the microphone or webcam, turn on access for desktop apps under Settings > Privacy & security, for both Microphone and Camera.

## 4. Connect

1. Shut the Pi down with `sudo poweroff` and wait for the green light to stop.
2. Connect the Pi's **USB-C port** to the Mac. The larger USB ports won't work for this. If macOS asks about the accessory, click **Allow**.
3. After about a minute the tray icon turns blue.
4. In Zoom, choose **Nightwire Mic** and **Nightwire Cam**. The picture is dark for about a second while the webcam starts.

## Every day

Plug the Pi in and give it about a minute. Before unplugging it, run `sudo poweroff` on the Pi, because cutting the power while it runs can damage the card.

| Tray icon | Meaning |
|---|---|
| Green | live: the mic or webcam is being sent |
| Blue | standby: connected, nothing is being sent |
| Amber | waiting for the Pi |
| Grey | mic and webcam both blocked |
| Red | a problem with the mic or webcam; the menu says which |

## Checking and changing things

On the Pi:

| Command or file | What it does |
|---|---|
| `nightwire-status` | Live view: packets, frames in and out, losses, delay |
| `sudo nightwire-test both` | Sends a test sound and picture, without the PC. Afterwards run `sudo systemctl start nightwire` |
| `/etc/nightwire.conf` | The mic and webcam names. The mic's can be 14 characters at most. Reboot after a change |
| `/etc/default/nightwire` | Extra options, see `nightwire-pi --help` |

On the PC, `nightwire-settings.txt` and `nightwire.log` are in the project folder. The log says which webcam mode is in use and how fast it runs.

## If something goes wrong

| Problem | Try this |
|---|---|
| Can't connect to the Pi after the first boot | Write the card again and retype the Wi-Fi details, or connect the Pi to the router by cable |
| Tray icon stays amber | Check that both are on the same network. Run `allow-firewall.bat` as administrator. If your router keeps devices apart, set `pi_address=` in `nightwire-settings.txt` and restart the app |
| Nothing appears on the Mac | Use a USB-C cable that carries data, plug in without a hub, and look for an **Allow** prompt |
| The mic is called "Capture Inactive" | Renaming the driver failed. It works the same under that name |
| No sound in Zoom | Check the level in the Mac's Sound settings first. Zoom's noise removal hides the test sound |
| Low frame rate | Compare "fps in" and "fps out" in `nightwire-status`. Low "in" points to the webcam or Wi-Fi, low "out" to USB. More light helps too |
| Crackling sound | Connect the Pi by Ethernet or use 5 GHz Wi-Fi. Or set a fixed buffer: `BRIDGE_OPTIONS="--jitter-ms 30"` |
| "No USB device controller" | Reboot once after installing |

## Updating

Copy the `pi` folder again and rerun the installer; your settings are kept. On the PC, quit the tray app, replace the files with the new version and start it again. If you build it yourself, run `pc\build.bat` first.
