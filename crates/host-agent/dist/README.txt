chalkroom-host: let people you allow in chalkroom control this computer
=======================================================================

While you share your entire screen in a chalkroom voice lounge, members can ask
to control your mouse and keyboard (one at a time) or to play with a game
controller (up to four). It can also let them use a service that runs on this
computer or in your network. Nothing happens unless you allow it in chalkroom.

Run it
------
  Windows:  double-click chalkroom-host.exe
  Linux:    ./chalkroom-host   (or double-click it, where your desktop allows)

There are no options and nothing to configure. It shows a one-time code. Open
chalkroom in a browser on this same computer and type the code there:

  - to be controlled: join voice, share your entire screen, tap the mouse button
  - to share or use a service: tap the plug button

The site you type the code into becomes the only one that can connect until you
close chalkroom-host. Keep its window open while it is in use.

Stop at any time: Ctrl+Alt+Shift+Q (Windows and X11), Enter in its window,
Ctrl+C, or Stop in chalkroom. Everything held down is released and every
shared connection is closed.

Linux: the first start
----------------------
chalkroom-host moves the mouse and types through virtual input devices
(/dev/uinput). The first time, it offers to set this up: press Enter and type
your password once. It installs 60-chalkroom-host.rules and uinput.conf under
/etc, which let whoever is logged in at this computer create those devices;
chalkroom-host itself never runs as root. If it still says it has no
permission, log out and back in once.

By hand instead: ./install.sh   To undo: ./install.sh --uninstall

Sharing a service (a port)
--------------------------
In chalkroom, tap the plug button and connect chalkroom-host. Under "From this
computer", type the address of what you want to share (for example
127.0.0.1:8188) and a name for it, then Add and Share with the room. The room
sees the name, never the address. You choose whether each person must ask first
or whether it is open to everyone in the room.

Whoever you let in can do whatever that service allows. Many tools have no
login; with some (ComfyUI, for one) that means running code on this computer.

To use a service someone else shares, run chalkroom-host as well and connect it
from the plug button: chalkroom shows a local address such as
http://127.0.0.1:41234 that works on this computer while you are connected.

Windows notes
-------------
- Controllers need the ViGEmBus driver:
  https://github.com/nefarius/ViGEmBus/releases
- Windows of apps running as administrator, UAC prompts and the lock screen can
  only be controlled when chalkroom-host runs as administrator too.
- This program is not code-signed: Windows SmartScreen may warn ("More info",
  then "Run anyway"). Check the download against SHA256SUMS.

Privacy
-------
chalkroom-host listens only on 127.0.0.1 and pairs only with a browser tab
where its one-time code was typed. It connects nowhere except to the addresses
you added in chalkroom, for the members you allowed. It never logs what anyone
types or what passes through a service, and writes no files (the Linux setup
above aside). A service you use from someone else appears on a 127.0.0.1 port:
other programs on this computer can reach it while you are connected.

The site you type the code into can do all of the above with this computer, so
type it only into the chalkroom site you use.
