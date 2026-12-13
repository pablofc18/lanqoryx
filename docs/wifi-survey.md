# WiFi survey

The WiFi survey compares the WiFi in each room of the home. It runs from the
browser of a phone or laptop, so it needs no app. Code:
[`src/wifi.rs`](../src/wifi.rs), [`web/wifi.html`](../web/wifi.html) and
[`web/wifi.js`](../web/wifi.js).

## How it measures

lanqoryx should run on a wired computer. Then the WiFi hop between the phone
and that computer is the bottleneck, and the test measures the WiFi rather
than the internet connection.

From the page at `/wifi`, in each room the browser:

1. Sends 30 small messages over a WebSocket that the server echoes back, and
   computes the median latency, the 95th percentile and the jitter.
2. Downloads incompressible data from the server over 4 parallel streams for
   6 seconds, ignoring the first second.
3. Uploads over 4 parallel streams for 6 seconds the same way.
4. Saves the result with the room name (1 to 40 characters) and the browser's
   user agent, to tell devices apart.

Results are stored in `wifi_tests` and shown on the dashboard per room. A
single result can be deleted through the API (`DELETE /api/wifi/results/{id}`,
see [HTTP API](api.md)); the dashboard has no button for it yet.

## Opening it from a phone

By default the dashboard listens on `127.0.0.1`, which a phone cannot reach.
To use the survey:

1. Set `listen = "0.0.0.0:7878"` in the configuration.
2. Allow the port from the local network only, for example
   `sudo ufw allow from 192.168.1.0/24 to any port 7878 proto tcp`.
3. Restart lanqoryx. The dashboard then shows a QR code that opens the test on
   the phone.

The dashboard has no authentication, so never expose that port to the
internet.
