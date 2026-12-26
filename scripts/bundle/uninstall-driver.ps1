# Removes the OpenLink driver from SteamVR. Close SteamVR first.
$ErrorActionPreference = "Stop"
$driver = Join-Path $PSScriptRoot "driver\openlink"
$paths = Join-Path $env:LOCALAPPDATA "openvr\openvrpaths.vrpath"
$runtime = ((Get-Content $paths -Raw | ConvertFrom-Json).runtime)[0]
& (Join-Path $runtime "bin\win64\vrpathreg.exe") removedriver $driver
