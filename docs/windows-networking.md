# The LAN port on Windows

On Windows the LAN port's wire is a **TAP-Windows6** adapter: OpenVPN's NDIS 6 TAP driver
(`tap0901`), signed by Microsoft's hardware compatibility program.  The machine opens the
adapter and reads and writes the guest's Ethernet frames whole, as it does a TAP interface on
Linux; LLC and SNA cross it as well as TCP/IP.  What is around the adapter -- an address for the
host, Windows' NAT, a bridge to a physical network -- is Windows' own, set up once.

Windows has no interface of its own through which a program may be a port of a virtual
network: Hyper-V's switch takes virtual machines and containers, and VirtualBox and VMware
reach the network through drivers of their own.  So the driver is a dependency, and making it
and its adapter is an administrator's work, once.  Running the machine needs no privilege: an
ordinary user opens the adapter.

Until a release ships an installer that does this, the steps are below.  When a boot finds no
TAP-Windows6, or no adapter of the declared name, it says so in a WARNING with what to do, and
the LAN port varies on with no wire: the machine still runs.

## Installing the driver and an adapter

1. Download `dist.win10.zip` from TAP-Windows6's releases
   (<https://github.com/OpenVPN/tap-windows6/releases>, 9.27.0 or later) and unpack it.
   An OpenVPN installation carries the same driver.
2. In an administrator's PowerShell, in the unpacked `amd64` folder (`arm64` on an ARM PC),
   note the TAP adapters the host has already (an OpenVPN installation's), then make one:

   ```powershell
   $before = (Get-NetAdapter | Where InterfaceDescription -like 'TAP-Windows Adapter V9*').InterfaceGuid
   .\devcon.exe install OemVista.inf tap0901
   ```

   This installs the driver, if the host lacks it, and makes one adapter, described as
   "TAP-Windows Adapter V9" (" #2", " #3" ... when there are others).  Running it again makes
   another.
3. Name the adapter just made -- the one that was not there before -- as the declaration names
   it (`solstice0` unless `[lan] tap` says otherwise):

   ```powershell
   $new = Get-NetAdapter | Where { $_.InterfaceDescription -like 'TAP-Windows Adapter V9*' -and $_.InterfaceGuid -notin $before }
   $new | Format-Table Name, InterfaceDescription   # one adapter
   Rename-NetAdapter -Name $new.Name -NewName solstice0
   ```

The adapter shows as disconnected until a machine opens it, and as up while one runs.  One
machine at a time opens an adapter: a second machine, or an OpenVPN connection, needs one of its
own.

## The networks

Each mode is set up once, in an administrator's PowerShell, around the adapter.  The guest has a
static address in every mode: no DHCP serves it.  `dhcp_end` is required by a shared NAT
declaration (it is macOS's DHCP pool) and is not used on Windows.

### A TAP adapter alone

```toml
[lan]
type = "2723-001"
tap = "solstice0"
```

The adapter as it is: give the host an address on it if the host is to reach the guest, and
bridge or route it as you like.  This is the declaration a Linux machine directory brings.

### Host-only

The host and the guest on a network of their own.

```powershell
Set-NetIPInterface -InterfaceAlias solstice0 -Dhcp Disabled
New-NetIPAddress -InterfaceAlias solstice0 -IPAddress 192.168.109.1 -PrefixLength 24
```

```toml
[lan]
type = "2723-001"
mode = "host-only"
tap = "solstice0"                  # the default
host_address = "192.168.109.1/24"
guest_address = "192.168.109.2"
```

The boot says what OS/400 is to be set to: the guest's address, no gateway.

### Shared NAT

The guest reaches the host's networks and the internet through Windows' NAT (WinNAT, which
Hyper-V's Default Switch uses; it comes with Hyper-V or the Containers feature).  The host
address as host-only's, and the NAT for its network:

```powershell
Set-NetIPInterface -InterfaceAlias solstice0 -Dhcp Disabled
New-NetIPAddress -InterfaceAlias solstice0 -IPAddress 192.168.108.1 -PrefixLength 24
New-NetNat -Name solstice -InternalIPInterfaceAddressPrefix 192.168.108.0/24
```

```toml
[lan]
type = "2723-001"
mode = "shared"
host_address = "192.168.108.1/24"
dhcp_end = "192.168.108.100"       # macOS's; not used on Windows
guest_address = "192.168.108.101"
dns = "1.1.1.1"
```

The boot says what OS/400 is to be set to: the guest's address, the host's as its gateway, the
name server.  One NAT serves one network: a second machine takes an adapter of its own on
another network, with a NAT of its own.

### Bridged

The guest on a physical network, as another host there.  Bridge the adapter with the physical
one: in Network Connections (`ncpa.cpl`), select both, then *Bridge Connections*.  The host's
address moves to the bridge.

```toml
[lan]
type = "2723-001"
mode = "bridged"
interface = "Ethernet"             # named in the boot's note only
guest_address = "192.168.1.50/24"
gateway = "192.168.1.1"
```

A bridged adapter keeps no IP settings of its own: an adapter is bridged, or host-only or shared
NAT's, not both.  For both, make a second adapter and name it, as steps 2 and 3 of
[Installing the driver and an adapter](#installing-the-driver-and-an-adapter) do, and name
each machine's in its `[lan] tap`.  The bridge forwards on the adapter about
10 seconds after a machine opens it; the guest's first ARP requests may go unanswered.

#### When the physical adapter is a Hyper-V switch's

A physical adapter that is the uplink of a Hyper-V external switch (WSL's bridged networking,
Docker's, a Hyper-V virtual machine's) cannot be bridged: the switch holds it.  A TAP adapter
cannot be a port of the switch either -- its ports are virtual machines' adapters and the host's.
Give the host an adapter of its own on the switch, let it carry the guest's MAC address, and
bridge that one with the TAP adapter:

```powershell
Get-VMSwitch | Format-Table Name, SwitchType, NetAdapterInterfaceDescription   # the switch's name
Add-VMNetworkAdapter -ManagementOS -SwitchName WSL_external -Name solstice-br
Set-VMNetworkAdapter -ManagementOS -Name solstice-br -MacAddressSpoofing On
```

Then bridge `solstice0` with `vEthernet (solstice-br)` in `ncpa.cpl`.  The switch's uplink and
the host's other adapters are left as they are; the bridge takes an address on the physical
network by DHCP, as another host there.

## Undoing it

Delete a bridge in `ncpa.cpl` first (right-click *Network Bridge*, *Delete*), then remove what
was made for the machine, and its adapter alone:

```powershell
Remove-VMNetworkAdapter -ManagementOS -Name solstice-br   # if made for a Hyper-V switch
Remove-NetNat -Name solstice -Confirm:$false
Remove-NetIPAddress -InterfaceAlias solstice0 -Confirm:$false
pnputil /remove-device (Get-NetAdapter -Name solstice0).PnPDeviceID
```

(`pnputil /remove-device` is Windows 10 2004's and later's; before it, `.\devcon.exe remove
"@<the PnPDeviceID>"` removes the one device.)  Remove the driver only when no TAP adapter is
left -- an OpenVPN installation's adapters use the same driver:

```powershell
Get-NetAdapter | Where InterfaceDescription -like 'TAP-Windows Adapter V9*'   # none listed
pnputil /enum-drivers                  # the driver's oemNN.inf, "TAP-Windows Provider V9"
pnputil /delete-driver oemNN.inf /uninstall
```

## When the boot warns

| The WARNING says | What to do |
|---|---|
| no TAP-Windows6 adapter | install the driver and make an adapter ([Installing the driver and an adapter](#installing-the-driver-and-an-adapter)) |
| no TAP-Windows6 adapter is named … | name one as the declaration does, or set `[lan] tap` to one the WARNING lists |

A boot refuses, rather than warns, when the adapter is there and cannot be used: another
program has it open (an OpenVPN connection, another machine), or it is disabled
(`Enable-NetAdapter -Name solstice0`).

## Ports Windows reserves

Hyper-V, WSL and WinNAT reserve ranges of TCP ports, and the ranges move as they start: a
station's port, the control socket's or a debugger's that was free before can be refused ("Windows
refuses the port: it is in a range Windows has reserved").  This lists the ranges:

```powershell
netsh interface ipv4 show excludedportrange protocol=tcp
```

Choose a port outside them in the chassis file.
