$ErrorActionPreference = 'Stop'
$ip = [Net.IPAddress]::Parse($env:VETO_PROBE_IP)
$socket = [Net.Sockets.Socket]::new($ip.AddressFamily, 'Stream', 'Tcp')
try {
    if ($ip.AddressFamily -eq 'InterNetworkV6' -and $ip.IsIPv4MappedToIPv6) {
        $socket.DualMode = $true
    }
    $pending = $socket.BeginConnect($ip, [int]$env:VETO_PROBE_PORT, $null, $null)
    if (-not $pending.AsyncWaitHandle.WaitOne(2000)) { exit 10060 }
    $socket.EndConnect($pending)
    exit 0
} catch {
    $cause = $_.Exception.GetBaseException()
    if ($cause -is [Net.Sockets.SocketException]) { exit $cause.NativeErrorCode }
    exit 1
} finally {
    $socket.Dispose()
}
