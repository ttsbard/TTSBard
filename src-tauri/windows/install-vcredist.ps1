$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$installer = Join-Path $PSScriptRoot 'vc_redist.x64.exe'
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri 'https://aka.ms/vc14/vc_redist.x64.exe' -OutFile $installer -TimeoutSec 120
    $signature = Get-AuthenticodeSignature -LiteralPath $installer
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(^|,\s*)O=Microsoft Corporation(,|$)') {
        throw 'Microsoft signature verification failed.'
    }
    $process = Start-Process -FilePath $installer -ArgumentList '/install','/passive','/norestart' -Verb RunAs -Wait -PassThru
    exit $process.ExitCode
} catch {
    Write-Output $_.Exception.Message
    exit 1
} finally {
    Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
}
