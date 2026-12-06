# Speak MCP (streamable HTTP) to rp on this machine with session-runner's
# rp client settings. Prints tool results only, never the credential.
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$srCfg = Get-Content 'C:\ProgramData\rusty-photon\session-runner.json' -Raw | ConvertFrom-Json
$script:McpUrl = $srCfg.mcp_server_url
$pair = '{0}:{1}' -f $srCfg.service_auth.username, $srCfg.service_auth.password
$script:AuthHeader = 'Basic ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($pair))
Remove-Variable pair, srCfg
$script:McpSession = $null
$script:McpProto = '2025-03-26'
$script:NextId = 1

function Invoke-McpRaw([hashtable]$Body) {
    $headers = @{ Authorization = $script:AuthHeader; Accept = 'application/json, text/event-stream' }
    if ($script:McpSession) { $headers['Mcp-Session-Id'] = $script:McpSession; $headers['MCP-Protocol-Version'] = $script:McpProto }
    $json = $Body | ConvertTo-Json -Depth 20 -Compress
    $resp = Invoke-WebRequest -Uri $script:McpUrl -Method Post -Headers $headers -ContentType 'application/json' -Body ([Text.Encoding]::UTF8.GetBytes($json)) -UseBasicParsing -TimeoutSec 120
    $sid = $resp.Headers['Mcp-Session-Id']
    if ($sid) { $script:McpSession = $sid }
    $text = if ($resp.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($resp.Content) } else { [string]$resp.Content }
    if (-not $text) { return $null }
    if ($resp.Headers['Content-Type'] -like 'text/event-stream*') {
        $last = $null
        foreach ($line in ($text -split "`n")) {
            if ($line.StartsWith('data:')) {
                $payload = $line.Substring(5).Trim()
                if ($payload) {
                    $msg = $payload | ConvertFrom-Json
                    if ($null -ne $msg.id -and $msg.id -eq $Body.id) { return $msg }
                    $last = $msg
                }
            }
        }
        return $last
    }
    return $text | ConvertFrom-Json
}

function Connect-Mcp {
    $init = Invoke-McpRaw @{ jsonrpc = '2.0'; id = ($script:NextId++); method = 'initialize'; params = @{ protocolVersion = $script:McpProto; capabilities = @{}; clientInfo = @{ name = 'l7-day-check'; version = '1' } } }
    if ($init.result.protocolVersion) { $script:McpProto = $init.result.protocolVersion }
    $null = Invoke-McpRaw @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
    "connected: $($init.result.serverInfo.name) $($init.result.serverInfo.version), protocol $script:McpProto"
}

# Call a tool; returns @{ IsError; Text } with the tool's text content.
function Invoke-Tool([string]$Name, [hashtable]$Arguments) {
    $msg = Invoke-McpRaw @{ jsonrpc = '2.0'; id = ($script:NextId++); method = 'tools/call'; params = @{ name = $Name; arguments = $Arguments } }
    if ($msg.error) { return @{ IsError = $true; Text = "JSON-RPC error $($msg.error.code): $($msg.error.message)" } }
    $texts = @($msg.result.content | Where-Object { $_.type -eq 'text' } | ForEach-Object { $_.text })
    return @{ IsError = [bool]$msg.result.isError; Text = ($texts -join "`n") }
}

function Show([string]$Label, $Result) {
    $flag = if ($Result.IsError) { 'TOOL ERROR' } else { 'ok' }
    "[{0}] {1} ({2})`n  {3}" -f (Get-Date).ToUniversalTime().ToString('HH:mm:ss.fffZ'), $Label, $flag, ($Result.Text -replace "`n", "`n  ")
}
