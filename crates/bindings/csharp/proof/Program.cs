switch (args)
{
    case ["parity", var schema]:
        SchemaParity.Run(schema);
        break;
    case ["local", var fixture]:
        LocalProof.Run(fixture);
        break;
    case ["remote"]:
        RemoteProof.Run();
        break;
    case ["device"]:
        DeviceProof.Run();
        break;
    default:
        Console.Error.WriteLine("usage: Proof.dll parity SCHEMA_JSON | local CONFORMANCE_TSV | remote | device");
        return 2;
}

return 0;
