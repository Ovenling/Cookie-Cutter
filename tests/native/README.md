# Private desktop matrix

Build the development binaries, then run the optional pinned profile:

```sh
devenv shell -- cargo build --workspace --locked --offline
devenv --profile native-tests shell -- python3 tests/native/x11.py
devenv --profile native-tests shell -- dev-test-compositors --output /path/to/new-results
```

The X11 check uses an authenticated Xvfb server with two RandR monitors,
a private bus and test logind. It checks the global shortcut, per-monitor
windows, drag coordinates, copied PNG pixels, cancellation and settings.

`--compositor sway niri plasma gnome mangowc labwc wayfire` selects cases.
`--bin-dir` selects already
built binaries. `--skip-copy` explicitly omits Copy and records that limitation;
it is useful when collecting capture evidence independently of clipboard work.
`--gnome-two-output` additionally verifies two fullscreen windows and frozen
per-output markers in a 2560x900 real portal composite. The optional
`--gnome-clipboard-lifecycle` checks retained clipboard helpers, independent
receivers, replacement, queued input, private logind lock policy and daemon
shutdown. Completed clipboard ownership survives lock, while new captures are
blocked and no editor windows remain mapped; shutdown releases the owner.
`--client-egl-platform x11` tests that the application explicitly selects Wayland
despite a conflicting inherited EGL setting. The default fixture removes that
setting instead of inheriting the host's choice.
The output directory must be new; choose one outside the source checkout.
The command exits nonzero when any case fails,
and preserves completed checks, errors, protocol traces, screenshots and logs.

Each case owns its temporary home/config/runtime, non-activating session bus,
minimal test logind, compositor process groups and clipboard. Sway is headless;
Niri, LabWC and Wayfire run inside owned Sway. KWin's Wayland server runs inside owned Xvfb for
software graphics and input. GNOME runs headlessly with a private `/dev` and
software Mesa. Its unsafe-mode control is confined to the owned bus; no GNOME
extension is installed. No fixture depends on sibling repositories at runtime.
The virtual input protocols/helper and session lifecycle approach were adapted
from the collection's Rolling Pin and Pantry fixtures.

MangoWC uses an owned x86_64 QEMU TCG guest with virtio/virgl graphics, backed by
host software rendering. No network or host device passthrough is enabled. The
guest mounts the Nix store read-only and exports results through its owned work
directory; it runs the application and nested compositors as the invoking UID.
Pinned fonts make rendering independent of host font configuration. A 10000ms
capture/mapping budget accommodates emulated CPU and cold executable paging;
this changes only the VM fixture configuration. Active guest logs use local
storage and are exported after completion. Mango's desktop animations remain
enabled, with editor namespace exceptions matching the documented user setup.

Sway, Niri, MangoWC, LabWC and Wayfire exercise native capture. Plasma/GNOME explicitly select `portal` and
launch the real xdg-desktop-portal frontend and desktop backend. The fixture
operates the visible consent dialog using private desktop input; it does not
replace Screenshot or pre-authorize the request. D-Bus monitoring records the
public and backend calls, including Request.Close during pending cancellation.
Consent coordinates are specific to the pinned software desktop at 1280x900;
screenshots make a changed dialog diagnosable.

Pending cancellation verifies that the app returns to idle and sends the public
Request.Close method. Some portal versions retain their own access dialog until
the desktop resolves it; that test runs last and teardown closes the owned
portal processes. A successful client cancellation does not certify dismissal
of the portal's permission dialog.

The representative app checks cover imported pixels, annotation interaction,
Copy PNG pixels/dimensions, source preservation, capture, Save dimensions and
cancellation. Imported Save As and Rolling Pin handoff are separate integration
tests. This matrix does not certify physical monitors, GPU drivers, fractional
scaling or a user's interactive desktop. Multiple outputs are covered only by
the optional two-output GNOME case.

Native cases present a synthetic wallpaper with known pixels, remove the live
wallpaper after capture, and verify stable frozen pixels across delayed frames.
Save must preserve those pixels, and the markers must be absent from the live
desktop after the editor closes. Fixture unit tests run with:

```sh
devenv --profile native-tests shell -- python3 -m unittest discover -s tests/native -p 'test_*.py'
```

KWin can render clients with its QPainter fallback even when its OpenGL scene
cannot initialize. Its real Screenshot2 backend can then return Cancelled. This
is a failed portal capture qualification, not proof of a successful screenshot;
the preceding import/Copy checks and backend logs remain available.
