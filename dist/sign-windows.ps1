<#
.SYNOPSIS
  Authenticode-signs Windows release binaries (etgold.exe, any bundled DLLs,
  and installers), using either a PFX/PKCS#12 file or a certificate already
  present in the Windows store (hardware token / Certum SimplySign virtual card).

.DESCRIPTION
  Ported from daccord's release signing pipeline and called by
  .github/workflows/release.yml. Everything is driven by env vars so no secret
  ever appears on a command line (and therefore never in a log).

  Two credential modes, checked in this order:

    WINDOWS_CERT_SHA1         thumbprint of a certificate in
                              Cert:\CurrentUser\My — signs via the store, so
                              the private key never has to be exportable. This
                              is the mode used with Certum's cloud key after
                              dist/simplysign-login.ps1 has mounted it.

    WINDOWS_CERT_PFX_BASE64   base64 of a code-signing .pfx, with
    WINDOWS_CERT_PASSWORD     its password (optional).

    WINDOWS_TIMESTAMP_URL     RFC-3161 timestamp server (optional; defaults to
                              http://timestamp.digicert.com; set to
                              http://time.certum.pl for Certum certificates).

  Pass -Required (as the tagged-release workflow does) to fail closed when
  credentials, targets, signing, timestamping, or trusted Authenticode
  verification fail.

.PARAMETER Path
  One or more files to sign (wildcards allowed). Files that already carry a
  valid signature are left untouched.

.PARAMETER Required
  Enables fail-closed release behavior.

.EXAMPLE
  ./dist/sign-windows.ps1 -Required dist/etgold-windows-x86_64/etgold.exe
#>
[CmdletBinding()]
param(
    [switch]$Required,
    [Parameter(Mandatory = $true, ValueFromRemainingArguments = $true)]
    [string[]]$Path
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$certSha1 = ($env:WINDOWS_CERT_SHA1 -replace '[^0-9a-fA-F]', '')
$useStore = -not [string]::IsNullOrWhiteSpace($certSha1)
$usePfx = -not [string]::IsNullOrWhiteSpace($env:WINDOWS_CERT_PFX_BASE64)

if (-not $useStore -and -not $usePfx) {
    $message = "Neither WINDOWS_CERT_SHA1 nor WINDOWS_CERT_PFX_BASE64 is set."
    if ($Required) { throw $message }
    Write-Host "::warning::$message Skipping optional local signing."
    exit 0
}

$timestampUrl = $env:WINDOWS_TIMESTAMP_URL
if ([string]::IsNullOrWhiteSpace($timestampUrl)) {
    $timestampUrl = 'http://timestamp.digicert.com'
}

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $roots = @(
        "${env:ProgramFiles(x86)}\Windows Kits\10\bin",
        "$env:ProgramFiles\Windows Kits\10\bin"
    ) | Where-Object { $_ -and (Test-Path $_) }

    $found = foreach ($root in $roots) {
        Get-ChildItem -Path $root -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\signtool\.exe$' }
    }
    $best = $found | Sort-Object -Property @{ Expression = {
        $name = $_.Directory.Parent.Name
        $parsed = $null
        if ([version]::TryParse($name, [ref]$parsed)) { $parsed } else { [version]'0.0.0.0' }
    } } -Descending | Select-Object -First 1
    if (-not $best) { throw "signtool.exe not found (is the Windows SDK installed on this runner?)" }
    return $best.FullName
}

$targets = @()
$missingPatterns = @()
foreach ($pattern in $Path) {
    $items = @(Get-Item -Path $pattern -ErrorAction SilentlyContinue)
    if ($items.Count -eq 0) {
        $missingPatterns += $pattern
        continue
    }
    foreach ($item in $items) {
        if ($item.PSIsContainer) { continue }
        $existing = Get-AuthenticodeSignature -FilePath $item.FullName -ErrorAction SilentlyContinue
        if ($existing -and $existing.Status -eq 'Valid') {
            Write-Host "Already signed, skipping: $($item.Name)"
            continue
        }
        $targets += $item.FullName
    }
}

if ($missingPatterns.Count -gt 0) {
    $message = "No file matched required signing pattern(s): $($missingPatterns -join ', ')"
    if ($Required) { throw $message }
    Write-Host "::warning::$message"
}

if ($targets.Count -eq 0) {
    if ($missingPatterns.Count -eq $Path.Count -and $Required) {
        throw "No requested Windows signing targets exist."
    }
    Write-Host "Nothing to sign (all existing targets already have valid signatures)."
    exit 0
}

$signtool = Find-SignTool
Write-Host "Using signtool: $signtool"

$pfxPath = $null
try {
    if ($useStore) {
        $cert = Get-ChildItem Cert:\CurrentUser\My -ErrorAction SilentlyContinue |
            Where-Object { $_.Thumbprint -eq $certSha1 } | Select-Object -First 1
        if (-not $cert) {
            throw "No certificate with thumbprint $certSha1 in Cert:\CurrentUser\My (is the SimplySign session still open?)"
        }
        Write-Host "Signing with store certificate: $($cert.Subject)"
        $signArgs = @('sign', '/fd', 'sha256', '/sha1', $certSha1)
    } else {
        $pfxPath = Join-Path ([System.IO.Path]::GetTempPath()) ("etgold-codesign-{0}.pfx" -f ([guid]::NewGuid()))
        [System.IO.File]::WriteAllBytes(
            $pfxPath,
            [System.Convert]::FromBase64String($env:WINDOWS_CERT_PFX_BASE64.Trim())
        )

        $signArgs = @('sign', '/fd', 'sha256', '/f', $pfxPath)
        if (-not [string]::IsNullOrEmpty($env:WINDOWS_CERT_PASSWORD)) {
            $signArgs += @('/p', $env:WINDOWS_CERT_PASSWORD)
        }
    }
    $signArgs += @('/tr', $timestampUrl, '/td', 'sha256', '/v')
    $signArgs += $targets

    $maxAttempts = 3
    for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
        & $signtool @signArgs
        if ($LASTEXITCODE -eq 0) { break }
        if ($attempt -eq $maxAttempts) {
            throw "signtool failed after $maxAttempts attempts (exit $LASTEXITCODE)"
        }
        $delay = $attempt * 15
        Write-Host "::warning::signtool attempt $attempt failed (exit $LASTEXITCODE); retrying in ${delay}s - usually a flaky timestamp server."
        Start-Sleep -Seconds $delay
    }

    & $signtool verify /pa /all /v @targets
    if ($LASTEXITCODE -ne 0) {
        $message = "signtool trust verification failed (exit $LASTEXITCODE)."
        if ($Required) { throw $message }
        Write-Host "::warning::$message Expected for a self-signed local rehearsal certificate."
    }

    Write-Host "Signed $($targets.Count) file(s)."
}
finally {
    if ($pfxPath -and (Test-Path $pfxPath)) { Remove-Item $pfxPath -Force -ErrorAction SilentlyContinue }
}
