# Reads the current media session as other apps see it, then asks it to seek to 0:07.
# The Windows 11 flyout shows no timeline, so this stands in for a client that seeks.
# Needs Windows PowerShell 5.1, which projects WinRT types; PowerShell 7 does not.
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1
function Await($operation, [Type]$type) {
    $task = $asTask.MakeGenericMethod($type).Invoke($null, @($operation))
    $task.Wait(-1) | Out-Null
    $task.Result
}
$managerType = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager,
    Windows.Media.Control, ContentType = WindowsRuntime]
$manager = Await ($managerType::RequestAsync()) $managerType
$session = $manager.GetCurrentSession()
if (-not $session) { 'no media session'; exit 1 }
$propertiesType = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionMediaProperties,
    Windows.Media.Control, ContentType = WindowsRuntime]
$properties = Await ($session.TryGetMediaPropertiesAsync()) $propertiesType
$timeline = $session.GetTimelineProperties()
[pscustomobject]@{
    App = $session.SourceAppUserModelId
    Title = $properties.Title
    Artist = $properties.Artist
    Album = $properties.AlbumTitle
    Position = $timeline.Position
    End = $timeline.EndTime
    Updated = $timeline.LastUpdatedTime
} | Format-List
# Time spans count 100 ns ticks.
$seeked = Await ($session.TryChangePlaybackPositionAsync(7 * 10000000)) ([bool])
"seek accepted: $seeked"
