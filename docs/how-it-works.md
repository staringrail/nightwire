# How it works

## The pieces

**The PC app** captures the microphone with WASAPI (through cpal) and the webcam with Media Foundation. Sound goes out from the audio driver's own thread, so nothing waits in a queue.

**The network** carries plain UDP, described in `pc/proto/src/lib.rs`:

- Sound is raw 16-bit PCM in 5 ms packets. Each packet repeats the previous one, so a single loss is repaired without asking for anything.
- Pictures are JPEGs in 1,400-byte pieces. If some are missing, the Pi asks for exactly those.
- The PC and the Pi find each other by broadcast.
- The Pi says when the Mac opens or closes the mic or camera, and the PC switches its own to match.

**The Pi** uses its USB-C port as a device instead of a host. Linux calls this a USB gadget: two standard kernel drivers, `uvc` for the webcam and `uac2` for the microphone, appear as one device. `nightwire-pi` feeds them.

## Keeping the sound delay short and steady

The PC's sound clock and the USB clock never run at exactly the same speed. Left alone, the buffer between them would slowly fill (more and more delay) or empty (crackles). The Pi watches the buffer and speeds playback up or down by a fraction of a percent.

It also looks for the shortest safe delay. Every five seconds it checks how close the buffer came to empty. With room to spare, it aims a little lower. After a dropout, it aims higher and waits before trying again. In simulated half-hour calls with light Wi-Fi jitter, the buffer settled around 10 ms. A fixed 20 ms setting averaged about 23 ms.

## Getting to 30 frames a second

The first working version looked choppy. There were several causes, each hiding the next.

1. **The webcam ran at 15 fps.** The capture library misread the webcam's list of frame rates and picked a slow mode. Webcams also halve their frame rate in dim light to get a brighter picture. The app now reads the modes itself and asks the webcam to keep its speed.

2. **The Pi's webcam driver assumed 15 fps.** Linux's `uvc` gadget driver cuts each frame into one USB packet per 0.125 ms of "frame time". Unless a program sets that time, it is 1/15 s, or 534 nearly empty packets per frame. The Pi 4 is slow per packet, however full it is. At roughly 0.375 ms each, that would allow only about 5 fps.

3. **The first fix wasn't enough.** With a frame time of 1/60 s, the Pi sent exactly 20 fps while receiving 30. A steady number like that points to a fixed cost per packet, because Wi-Fi trouble would make it jump around. Asking for only 32 packets, and doubling their size to 2,048 bytes, the most the Pi 4's USB buffers hold, gave it room.

4. **Frames got too big.** In dim light the picture is grainy, and the webcam's own JPEGs get much larger. When they average more than 130 KB, the app takes raw pictures and compresses them itself, adjusting the quality to stay near 90 KB. Preparing and sending a frame that way takes about 5 ms on the original PC.

Steps 3 and 4 went in together and took it from 20 to 30 fps.

## Naming the microphone

macOS shows the Pi's microphone as "Capture Inactive". The text is fixed inside the kernel's `uac2` driver, where no setting reaches it. The installer makes a copy of the driver with only that text replaced and puts it where Linux looks first. The original stays untouched, and Nightwire falls back to it if the copy doesn't load. After a kernel update the copy is made again.

## Reconnecting

The Pi 4's USB controller doesn't always come back after a disconnect. `nightwire-pi` notices when the computer hasn't connected for 30 seconds and exits. Its service then restarts it and resets the USB port.
