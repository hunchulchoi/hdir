# One row per service, as JSON. Kept in ASCII: Windows PowerShell 5.1 reads a
# script without a byte order mark in the system's code page.
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false

function Plain($text) { ([string]$text) -replace '[\x00-\x1f]', ' ' }

# (a service this user may not read is left out)
$rows = @(Get-Service -ErrorAction SilentlyContinue | Sort-Object Name | ForEach-Object {
    $status = [string]$_.Status
    $state = 'off'
    if ($status -eq 'Running') { $state = 'ok' }
    @{
        id    = Plain $_.Name
        cells = @((Plain $_.Name), $status, (Plain $_.DisplayName))
        state = $state
    }
})

ConvertTo-Json -Depth 4 -Compress @{ rows = $rows }
