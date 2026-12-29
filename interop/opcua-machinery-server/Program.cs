// The press of examples/machinery_server.rs as an OPC UA server, made with the
// official packages of the OPC Foundation only.
//
//   dotnet run -- <port> <folder for certificates> [<file for received orders>]
//
// The file gets each new state of each job order as this SDK understands it, in
// its own JSON, one per line. So errors that a client makes both when it writes
// and when it reads do not stay hidden.
// No encryption and no users: for comparisons on one computer.

using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;
using Opc.Ua;
using Opc.Ua.ISA95.JobControl.V2;
using Opc.Ua.ISA95.Server.Providers;
using Opc.Ua.Machinery.Result;
using Opc.Ua.Machinery.Server;
using Opc.Ua.Machinery.Server.Builders;
using Opc.Ua.Machinery.Server.Results;
using Opc.Ua.Machinery.Server.StateMachines;
using Opc.Ua.Server.Hosting;

var port = int.Parse(args[0]);
var builder = Host.CreateApplicationBuilder(Array.Empty<string>());
builder.Logging.SetMinimumLevel(LogLevel.Warning);

var jobs = new InMemoryIsa95JobControlProvider(
    new Isa95JobControlProviderOptions { MaxJobOrders = 100 }, TimeProvider.System);
foreach (var facet in jobs.GetType().GetInterfaces().Where(i => i.Name.StartsWith("IIsa95")))
{
    builder.Services.AddSingleton(facet, _ => jobs);
}
builder.Services.AddOpcUa().AddServer(options =>
{
    options.ApplicationName = "WoopsaInteropMachine";
    options.ApplicationUri = "urn:localhost:WoopsaInteropMachine";
    options.ProductUri = "urn:WoopsaInteropMachine";
    options.EndpointUrls.Add($"opc.tcp://127.0.0.1:{port}/machine");
    options.PkiRoot = args[1];
    options.IncludeUnsecurePolicyNone = true;
    options.IncludeSignAndEncryptPolicies = false;
    options.IncludeEccPolicies = false;
    options.AnonymousAccess = AnonymousAccess.Unrestricted;
    options.UserTokenPolicies.Add(new OpcUaUserTokenPolicy { TokenType = UserTokenType.Anonymous });
})
.AddMachinery()
.ConfigureMachinery(async context =>
{
    IProcessValueHandle? pressure = null;
    ISA95JobResponseProviderObjectState? jobResults = null;
    BaseVariableState? power = null, energy = null;
    var machine = await context.AddMachine(QualifiedName.From("Press"))
        .WithIdentification(id =>
        {
            id.Manufacturer = new LocalizedText("en", "Example Presses");
            id.SerialNumber = "0042";
            id.ProductInstanceUri = "https://example.com/press/0042";
            id.YearOfConstruction = 2026;
        })
        .WithMonitoring(monitoring => monitoring
            .WithMachineryItemState(MachineryItemStateValue.NotExecuting)
            .WithOperationMode(MachineryOperationModeValue.Processing))
        .WithProcessValue(QualifiedName.From("Pressure"), value => value
            .WithSignalTag("PT-101")
            .WithEngineeringUnits(Unit(4342098, "bar", "bar"), new Opc.Ua.Range(250, 0))
            .WithLimits(highHigh: 220, high: 200)
            .WithSetpoint(180)
            .WithStatus(6, 0)
            .WithValue(0)
            .Bind(out pressure))
        .WithEnergy(resources => resources.AddResource(MachineryEnergyCarrier.Electricity, resource =>
        {
            resource.Main.WithApplicationTag("Press");
            resource.Main.AddMeasurementValue(QualifiedName.From("AcActivePowerTotal"), 150f, Unit(5723220, "W", "watt"), 1412);
            resource.Main.AddMeasurementValue(QualifiedName.From("AcActiveEnergyTotalImportHp"), 0.0, Unit(5720146, "W·h", "watt hour"), 1002);
            var children = new List<BaseInstanceState>();
            resource.Main.State.GetChildren(context.Context, children);
            power = (BaseVariableState)children.Single(c => c.BrowseName.Name == "AcActivePowerTotal");
            energy = (BaseVariableState)children.Single(c => c.BrowseName.Name == "AcActiveEnergyTotalImportHp");
        }))
        .WithJobManagement(management => jobResults = management
            .WithJobOrderReceiver(jobs).WithJobResponseProvider(jobs).WithJobOrderCatalog(jobs)
            .State.JobOrderResults)
        .WithResultManagement(results => results.WithInMemoryStore(1000).WithResultsFolder(10))
        .BuildAsync();
    var press = new Press(jobs, machine.ItemState!, machine.Results!, pressure!, (watts, consumed) =>
    {
        power!.Value = (float)watts;
        energy!.Value = (double)energy.Value + consumed;
        power.ClearChangeMasks(context.Context, false);
        energy.ClearChangeMasks(context.Context, false);
    });
    var eventType = await AddJobEventTypeAsync(context);
    _ = Task.Run(async () =>
    {
        try { await Task.WhenAny(press.RunAsync(), ReportJobsAsync(jobs, press, context.Context, jobResults!, eventType, args.ElementAtOrDefault(2))).Unwrap(); }
        catch (Exception error) { Console.Error.WriteLine(error); Environment.Exit(1); }
    });
});

using var host = builder.Build();
await host.StartAsync();
Console.WriteLine("READY");
await host.WaitForShutdownAsync();

static EUInformation Unit(int id, string symbol, string name) => new()
{
    NamespaceUri = "http://www.opcfoundation.org/UA/units/un/cefact",
    UnitId = id,
    DisplayName = new LocalizedText(symbol),
    Description = new LocalizedText(name),
};

/// The specification's event type is abstract, so events need a type of their own.
static async Task<NodeId> AddJobEventTypeAsync(IMachineryBuildContext context)
{
    var index = context.Context.NamespaceUris.GetIndex("http://opcfoundation.org/UA/ISA95-JOBCONTROL_V2/");
    var type = new BaseObjectTypeState
    {
        SuperTypeId = new NodeId(1006, (ushort)index),
        NodeId = NodeId.Parse($"ns={context.InstanceNamespaceIndex};s=JobOrderStatusEventInstanceType"),
        BrowseName = new QualifiedName("JobOrderStatusEventInstanceType", context.InstanceNamespaceIndex),
        DisplayName = new LocalizedText("JobOrderStatusEventInstanceType"),
    };
    await context.Manager.AddPredefinedNodeAsync(type, default);
    return type.NodeId;
}

/// Reports every new state of a job order, which the packages leave to the server.
static async Task ReportJobsAsync(InMemoryIsa95JobControlProvider jobs, Press press, ISystemContext context,
    ISA95JobResponseProviderObjectState source, NodeId eventType, string? file)
{
    await foreach (var change in jobs.SubscribeAsync(default))
    {
        if (file != null)
        {
            using var encoder = new JsonEncoder(context.AsMessageContext(), JsonEncoderOptions.Verbose);
            encoder.WriteEncodeable("JobOrder", change.JobOrder);
            await File.AppendAllTextAsync(file, encoder.CloseAndReturnText().ReplaceLineEndings("") + "\n");
        }
        var response = await press.RespondAsync(change.JobOrderId, change.State);
        var report = new ISA95JobOrderStatusEventState(null);
        report.Initialize(context, source, EventSeverity.Medium, new LocalizedText($"{change.JobOrderId}: {change.StateText.Text}"));
        report.CreateOrReplaceEventType(context, null, true).Value = eventType;
        report.CreateOrReplaceJobOrder(context, null, true).Value = change.JobOrder;
        report.CreateOrReplaceJobState(context, null, true).Value = change.State;
        report.CreateOrReplaceJobResponse(context, null, true).Value = response!;
        source.ReportEvent(context, report);
    }
}

/// Executes one job order after the other, like the Rust example.
sealed class Press(InMemoryIsa95JobControlProvider jobs, IMachineryItemStateController state,
    IMachineryResultPublisher results, IProcessValueHandle pressure, Action<double, double> consume)
{
    const double TimePerPart = 0.2;

    public async Task RunAsync()
    {
        while (true)
        {
            string? id = null;
            foreach (var job in (await jobs.GetJobOrdersV2Async(default)).ToArray()!)
            {
                if (Number(job.State) == 2) { id = job.JobOrder.JobOrderID; break; }
            }
            if (id == null) { await Task.Delay(10); continue; }
            await ExecuteAsync(id);
            await state.SetStateAsync(MachineryItemStateValue.NotExecuting, default);
            await pressure.SetValueAsync(0, default);
            consume(150, 0);
        }
    }

    static uint Number(ArrayOf<ISA95StateDataType> state) => state.ToArray()![0].StateNumber;

    async Task<ISA95JobOrderAndStateDataType?> FindAsync(string id) =>
        (await jobs.GetJobOrdersV2Async(default)).ToArray()!.FirstOrDefault(j => j.JobOrder.JobOrderID == id);

    async Task ExecuteAsync(string id)
    {
        var order = (await FindAsync(id))!.JobOrder;
        var planned = order.JobOrderParameters.IsNull ? 1 : order.JobOrderParameters.ToArray()!
            .Where(p => p.ID == "RunsPlanned").Select(p => Convert.ToInt32(p.Value.AsBoxedObject())).FirstOrDefault(1);
        if (planned == 0) planned = int.MaxValue;
        await jobs.TransitionAsync(id, Isa95JobExecutionTransition.MarkReady, default);
        await jobs.TransitionAsync(id, Isa95JobExecutionTransition.BeginExecution, default);
        await state.SetStateAsync(MachineryItemStateValue.Executing, default);
        var pressures = new List<double>();
        while (pressures.Count < planned)
        {
            var number = await FindAsync(id) is { } job ? Number(job.State) : 0;
            if (number == 4) { await Task.Delay(10); continue; }
            if (number != 3) return;
            var value = 180 * (1 + pressures.Count % 5 / 1000.0);
            await pressure.SetValueAsync(value, default);
            consume(4200, 4200 * TimePerPart / 3600);
            await Task.Delay(TimeSpan.FromSeconds(TimePerPart));
            pressures.Add(value);
            await RespondAsync(id, null, ("RunsCompleted", (uint)pressures.Count), ("GoodQuantity", (double)pressures.Count));
        }
        var fields = ResultMetaDataTypeFields.JobId | ResultMetaDataTypeFields.IsSimulated | ResultMetaDataTypeFields.ResultState
            | ResultMetaDataTypeFields.ResultEvaluation | ResultMetaDataTypeFields.CreationTime;
        await results.PublishAsync(new MachineryResult(new ResultDataType
        {
            ResultMetaData = new ResultMetaDataType
            {
                EncodingMask = (uint)fields,
                ResultId = $"{id}-result",
                JobId = id,
                IsSimulated = true,
                ResultState = 1,
                ResultEvaluation = ResultEvaluationEnum.OK,
                CreationTime = DateTime.UtcNow,
            },
            ResultContent = [new Variant(pressures.ToArray())],
        }), default);
        await RespondAsync(id, null, ("JobResult", 1));
        await jobs.TransitionAsync(id, Isa95JobExecutionTransition.Complete, default);
    }

    readonly Dictionary<string, ISA95JobResponseDataType> responses = [];
    readonly SemaphoreSlim responding = new(1);

    /// Creates the response when a job begins, which the packages leave to the
    /// server, too, and keeps its state and its data up to date.
    public async Task<ISA95JobResponseDataType?> RespondAsync(string id, ArrayOf<ISA95StateDataType>? state,
        params (string Id, Variant Value)[] data)
    {
        await responding.WaitAsync();
        try
        {
            var number = state is { } known ? Number(known) : 0;
            if (number is 1 or 2) responses.Remove(id);
            if (!responses.TryGetValue(id, out var response))
            {
                if (number != 3) return null;
                response = new ISA95JobResponseDataType
                {
                    JobResponseID = Guid.NewGuid().ToString(),
                    JobOrderID = id,
                    StartTime = DateTime.UtcNow,
                    EncodingMask = (uint)ISA95JobResponseDataTypeFields.StartTime,
                };
            }
            response = (ISA95JobResponseDataType)response.Clone();
            if (state is { } current) response.JobState = current;
            if (number is 5 or 6)
            {
                response.EndTime = DateTime.UtcNow;
                response.EncodingMask |= (uint)ISA95JobResponseDataTypeFields.EndTime;
            }
            if (data.Length > 0)
            {
                var all = response.JobResponseData.IsNull ? [] : response.JobResponseData.ToArray()!.ToList();
                foreach (var (name, value) in data)
                {
                    var parameter = new ISA95ParameterDataType { ID = name, Value = value };
                    var index = all.FindIndex(p => p.ID == name);
                    if (index < 0) all.Add(parameter); else all[index] = parameter;
                }
                response.JobResponseData = all.ToArray();
                response.EncodingMask |= (uint)ISA95JobResponseDataTypeFields.JobResponseData;
            }
            responses[id] = response;
            if (number is 5 or 6)
            {
                // The provider takes a response only once. Until then, it is in the events only.
                var receipt = await jobs.ReceiveJobResponseAsync(response, default);
                if (receipt.ReturnStatus != 1) throw new InvalidOperationException($"response of {id}: {receipt.Result}");
            }
            return response;
        }
        finally { responding.Release(); }
    }
}
