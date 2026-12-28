// Drives the original C# WoopsaClient against the Rust weather_station example
// and compares every value sent with what the server holds and sends back.
// WOOPSA_USER, WOOPSA_PASS and WOOPSA_CA_FILE add authentication and HTTPS.
// Usage: see docs/interop-reproduction.md, section 6.
using System.Collections.Specialized;
using System.Globalization;
using System.Net;
using System.Net.Security;
using System.Reflection;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using Woopsa;

CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
const string W = "/WeatherStation/";
var url = args[0];
var user = Environment.GetEnvironmentVariable("WOOPSA_USER");
var password = Environment.GetEnvironmentVariable("WOOPSA_PASS");
var caFile = Environment.GetEnvironmentVariable("WOOPSA_CA_FILE");
var http = new HttpClient(Handler());
int bad = 0;

void Check(string what, object sent, object got)
{
    bool ok = Equals(sent, got);
    if (!ok)
    {
        bad++;
    }
    Console.WriteLine($"{(ok ? "OK  " : "BAD ")} {what}: sent={sent} got={got}");
}

// Like the handler of the original client, plus the trusted certificate.
HttpClientHandler Handler()
{
    var handler = new HttpClientHandler();
    if (user != null)
    {
        handler.Credentials = new NetworkCredential(user, password);
    }
    if (caFile != null)
    {
        var root = X509Certificate2.CreateFromPem(File.ReadAllText(caFile));
        handler.ServerCertificateCustomValidationCallback = (_, certificate, chain, errors) =>
        {
            chain!.ChainPolicy.TrustMode = X509ChainTrustMode.CustomRootTrust;
            chain.ChainPolicy.CustomTrustStore.Add(root);
            chain.ChainPolicy.RevocationMode = X509RevocationMode.NoCheck;
            return !errors.HasFlag(SslPolicyErrors.RemoteCertificateNameMismatch) && chain.Build(certificate!);
        };
    }
    return handler;
}

async Task<string> Raw(string path)
{
    var body = await http.GetStringAsync(url + "/read" + path);
    var value = JsonDocument.Parse(body).RootElement.GetProperty("Value").ToString();
    return value is "True" or "False" ? value.ToLowerInvariant() : value;
}

using var client = new WoopsaClient(url);
var p = client.ClientProtocol;
if (user != null && caFile == null)
{
    try
    {
        p.Read(W + "Altitude");
        Check("without credentials", "denied", "answered");
    }
    catch (WoopsaException)
    {
        Check("without credentials", "denied", "denied");
    }
    client.Username = user;
    client.Password = password;
}
if (caFile != null)
{
    // The original client cannot be given a certificate, so replace its
    // private HttpClient; everything above the TLS connection stays original.
    var type = typeof(WoopsaClientProtocol);
    const BindingFlags Hidden = BindingFlags.NonPublic | BindingFlags.Instance;
    type.GetField("_httpClient", Hidden)!.SetValue(p, http);
    type.GetField("_credentialsChanged", Hidden)!.SetValue(p, false);
}

var values = new[]
{
    ("Altitude", "-12345"),
    ("Altitude", "9007199254740993"),
    ("Sensitivity", "0.125"),
    ("IsRaining", "true"),
    ("City", "Zürich & Genève = 100% + \"日本\" \\ #"),
    ("Thermostat/SetPoint", "21.75"),
};
foreach (var (path, v) in values)
{
    Check("write echo " + path, v, p.Write(W + path, v).AsText);
    Check("C# read    " + path, v, p.Read(W + path).AsText);
    Check("raw read   " + path, v, await Raw(W + path));
}

var date = new NameValueCollection { { "date", "2026-12-28" } };
Check("invoke", "sunny", p.Invoke(W + "GetWeatherAtDate", date).AsText);
Check("meta name", "WeatherStation", p.Meta("/WeatherStation").Name);
try
{
    p.Read(W + "Nope");
    Check("not found", "exception", "none");
}
catch (WoopsaNotFoundException)
{
    Check("not found", "typed", "typed");
}

var multi = new WoopsaClientMultiRequest();
var written = multi.Write(W + "Altitude", 77);
var read = multi.Read(W + "Altitude");
client.ExecuteMultiRequest(multi);
Check("multi write", "77", written.Result.Value.AsText);
Check("multi read", "77", read.Result.Value.AsText);

var seen = new List<long>();
int Count()
{
    lock (seen)
    {
        return seen.Count;
    }
}

void WaitForCount(int expected)
{
    for (int i = 0; i < 100 && Count() < expected; i++)
    {
        Thread.Sleep(50);
    }
}

p.Write(W + "Altitude", "0");
var interval = TimeSpan.FromMilliseconds(10);
var sub = client.SubscriptionChannel.Subscribe(W + "Altitude", (_, e) =>
{
    lock (seen)
    {
        seen.Add(e.Notification.Value.ToInt64());
    }
}, interval, interval);
WaitForCount(1);
for (int i = 1; i <= 100; i++)
{
    p.Write(W + "Altitude", i.ToString());
    Thread.Sleep(40);
}
WaitForCount(101);
lock (seen)
{
    Check("subscription 0..100 in order", string.Join(",", Enumerable.Range(0, 101)), string.Join(",", seen));
}

sub.Unsubscribe();
Thread.Sleep(300);
int before = Count();
p.Write(W + "Altitude", "5000");
Thread.Sleep(400);
Check("silent after unsubscribe", before, Count());

Console.WriteLine(bad == 0 ? "C# CLIENT -> RUST SERVER: ALL OK" : $"{bad} BAD");
Environment.Exit(bad == 0 ? 0 : 1);
