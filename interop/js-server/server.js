// The original JavaScript WoopsaServer with the model of its demo.
// Usage: node server.js <port> [<user> <password>]
"use strict";

const woopsa = require("woopsa");

const [port, user, password] = process.argv.slice(2);
const weatherStation = {
  Temperature: 24.2,
  IsRaining: false,
  Sensitivity: 0.5,
  Altitude: 430,
  City: "Geneva",
  Thermostat: { SetPoint: 24.0 },
  GetWeatherAtDate(date) {
    return date.getDay() === 1 ? "rainy" : "sunny";
  },
};

new woopsa.Server(weatherStation, {
  port: Number(port),
  typer: (path, inferred) => (path === "/GetWeatherAtDate/date" ? "DateTime" : inferred),
  checkAuthenticate: user ? (name, pass) => name === user && pass === password : null,
});
