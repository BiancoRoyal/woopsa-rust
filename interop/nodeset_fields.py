#!/usr/bin/env python3
"""Lists the data types of the OPC UA companion specifications for machinery.

The test `types_match_the_nodesets` compares the Rust types with this list:

    git clone https://github.com/OPCFoundation/UA-Nodeset
    python3 -I interop/nodeset_fields.py UA-Nodeset > src/machinery/nodeset_fields.txt
"""

import subprocess
import sys
import xml.etree.ElementTree as ElementTree
from pathlib import Path

FILES = {
    "Schema/Opc.Ua.NodeSet2.xml": ["EUInformation", "Range", "RelativePathElement"],
    "ISA95-JOBCONTROL/opc.ua.isa95-jobcontrol.nodeset2.xml": None,
    "Machinery/Jobs/Opc.Ua.Machinery.Jobs.Nodeset2.xml": None,
    "Machinery/Result/Opc.Ua.Machinery_Result.NodeSet2.xml": None,
}
# Subtypes that look the same in JSON.
SAME = {
    "TrimmedString": "String", "UriString": "String", "DecimalString": "String",
    "NodeId": "String", "QualifiedName": "String", "UtcTime": "DateTime",
    "Duration": "Double", "OutputInfoType": "Byte",
}
XML = "{http://opcfoundation.org/UA/2011/03/UANodeSet.xsd}"

repository = Path(sys.argv[1])
commit = subprocess.run(
    ["git", "-C", str(repository), "rev-parse", "HEAD"],
    check=True, capture_output=True, text=True,
).stdout.strip()
print(f"# OPCFoundation/UA-Nodeset {commit}, made by interop/nodeset_fields.py")

names = {}  # full node id of each data type
types = []
for file, wanted in FILES.items():
    root = ElementTree.parse(repository / file).getroot()
    uris = ["http://opcfoundation.org/UA/"]
    uris += [uri.text for uri in root.iterfind(f"{XML}NamespaceUris/{XML}Uri")]
    aliases = {a.get("Alias"): a.text for a in root.iter(f"{XML}Alias")}

    def full(node_id):
        node_id = aliases.get(node_id, node_id)
        if node_id.startswith("ns="):
            index, rest = node_id[3:].split(";", 1)
            return f"nsu={uris[int(index)]};{rest}"
        return node_id

    for node in root.iter(f"{XML}UADataType"):
        name = node.get("BrowseName").split(":")[-1]
        names[full(node.get("NodeId"))] = name
        definition = node.find(f"{XML}Definition")
        if definition is not None and (wanted is None or name in wanted):
            fields = [
                (f.get("Name"), full(f.get("DataType", "i=24")), f.get("ValueRank") == "1",
                 f.get("IsOptional") == "true", f.get("Value"))
                for f in definition
            ]
            types.append((name, full(node.get("NodeId")), fields))

for name, node_id, fields in types:
    print(f"{name} {node_id}")
    for field, data_type, array, optional, value in fields:
        if value is not None:
            print(f"  {field} {value}")
            continue
        data_type = names[data_type]
        data_type = SAME.get(data_type, data_type) + ("[]" if array else "")
        print(f"  {field} {data_type}{' optional' if optional else ''}")
