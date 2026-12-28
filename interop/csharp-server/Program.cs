// The original C# WoopsaServer with HTTP Basic authentication, as the
// counterpart for the Rust client. Same model as the C# WoopsaDemoServer.
// Usage: csharp-server <port> <user> <password>; stop it with Ctrl+C.
using Woopsa;

var server = new WoopsaServer(new WeatherStation(), int.Parse(args[0]));
server.Authenticator = new SimpleAuthenticator("Interop", (_, e) =>
{
    e.IsAuthenticated = e.Username == args[1] && e.Password == args[2];
});
Console.WriteLine($"C# server on port {args[0]}, user {args[1]}");
Thread.Sleep(Timeout.Infinite);

public class Thermostat
{
    public double SetPoint { get; set; } = 20;
}

[WoopsaVisibility(WoopsaVisibility.DefaultIsVisible)]
public class WeatherStation
{
    public double Temperature { get; } = 24.2;
    public bool IsRaining { get; set; }
    public int Altitude { get; set; } = 430;
    public double Sensitivity { get; set; } = 0.5;
    public string City { get; set; } = "Geneva";
    public Thermostat Thermostat { get; } = new();

    public string GetWeatherAtDate(DateTime date)
    {
        return date.DayOfWeek == DayOfWeek.Monday ? "rainy" : "sunny";
    }
}
