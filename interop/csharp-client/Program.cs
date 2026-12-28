// Drives the original C# WoopsaClient against the Rust weather_station example
// and compares every value sent with what the server holds and sends back.
// Usage: see docs/interop-reproduction.md, section 6.
using System.Collections.Specialized; using System.Globalization; using System.Text.Json; using Woopsa;
CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
var url = args[0]; int bad = 0; var http = new HttpClient();
void Check(string what, object sent, object got) { bool ok = Equals(sent, got); if (!ok) bad++; Console.WriteLine($"{(ok ? "OK  " : "BAD ")} {what}: sent={sent} got={got}"); }
using var client = new WoopsaClient(url); var p = client.ClientProtocol; const string W = "/WeatherStation/";
async Task<string> Raw(string path) => JsonDocument.Parse(await http.GetStringAsync(url + "/read" + path)).RootElement.GetProperty("Value").ToString();
foreach (var (path, v) in new[] { ("Altitude","-12345"), ("Altitude","9007199254740993"), ("Sensitivity","0.125"), ("IsRaining","true"), ("City","Zürich & Genève = 100% + \"日本\" \\ #"), ("Thermostat/SetPoint","21.75") }) {
  Check("write echo " + path, v, p.Write(W + path, v).AsText);
  Check("C# read    " + path, v, p.Read(W + path).AsText);
  var raw = await Raw(W + path); Check("raw read   " + path, v, raw is "True" or "False" ? raw.ToLower() : raw);
}
Check("invoke", "sunny", p.Invoke(W + "GetWeatherAtDate", new NameValueCollection { { "date", "2026-12-28" } }).AsText);
Check("meta name", "WeatherStation", p.Meta("/WeatherStation").Name);
try { p.Read(W + "Nope"); Check("not found", "exception", "none"); } catch (WoopsaNotFoundException) { Check("not found", "typed", "typed"); }
var m = new WoopsaClientMultiRequest(); var w1 = m.Write(W + "Altitude", 77); var r1 = m.Read(W + "Altitude"); client.ExecuteMultiRequest(m);
Check("multi read", "77", r1.Result.Value.AsText);
var seen = new List<long>(); p.Write(W + "Altitude", "0");
var sub = client.SubscriptionChannel.Subscribe(W + "Altitude", (s, e) => { lock (seen) seen.Add(e.Notification.Value.ToInt64()); }, TimeSpan.FromMilliseconds(10), TimeSpan.FromMilliseconds(10));
for (int i = 0; i < 100 && seen.Count == 0; i++) Thread.Sleep(50);
for (int i = 1; i <= 100; i++) { p.Write(W + "Altitude", i.ToString()); Thread.Sleep(40); }
for (int i = 0; i < 40 && (seen.Count == 0 || seen[^1] != 100); i++) Thread.Sleep(50);
lock (seen) Check("subscription 0..100 in order", string.Join(",", Enumerable.Range(0, 101)), string.Join(",", seen));
sub.Unsubscribe(); Thread.Sleep(300); int n = seen.Count; p.Write(W + "Altitude", "5000"); Thread.Sleep(400); Check("silent after unsubscribe", n, seen.Count);
Console.WriteLine(bad == 0 ? "C# CLIENT -> RUST SERVER: ALL OK" : $"{bad} BAD"); Environment.Exit(bad == 0 ? 0 : 1);
