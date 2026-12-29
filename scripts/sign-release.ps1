[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Thumbprint,
    [Parameter(Mandatory)][string]$OutDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$Thumbprint"
$rsa = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($cert)
try {
    $expected = [IO.File]::ReadAllBytes((Join-Path $root 'assets\release-public.blob'))
    $key = $rsa.Key.Export([Security.Cryptography.CngKeyBlobFormat]::GenericPublicBlob)
    if ([Convert]::ToBase64String($key) -cne [Convert]::ToBase64String($expected)) {
        throw 'Certificate does not match the key embedded in the updater'
    }
    $tool = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe' |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (!$tool) { throw 'Windows SDK signtool required' }
    $dir = New-Item -ItemType Directory -Force -Path $OutDir
    $path = Join-Path $dir.FullName 'synxclip.exe'
    Copy-Item -LiteralPath (Join-Path $root 'target\release\synxclip.exe') -Destination $path
    & $tool.FullName sign /sha1 $Thumbprint /s My /fd SHA256 $path
    if ($LASTEXITCODE -ne 0 -or (Get-AuthenticodeSignature -LiteralPath $path).SignerCertificate.Thumbprint -ne $Thumbprint) {
        throw 'Could not sign release'
    }
    $stream = [IO.File]::OpenRead($path)
    try {
        $sig = $rsa.SignData($stream, [Security.Cryptography.HashAlgorithmName]::SHA256,
            [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    } finally { $stream.Dispose() }
    [IO.File]::WriteAllBytes("$path.sig", $sig)
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$path.sha256" -Value "$hash  synxclip.exe" -Encoding ASCII
    # Setup uses the same verified image. Its filename selects install mode.
    Copy-Item -LiteralPath $path -Destination (Join-Path $dir.FullName 'synxclip-Setup.exe')
    Write-Output $hash
} finally { if ($rsa) { $rsa.Dispose() } }
