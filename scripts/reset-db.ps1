[CmdletBinding()]
param(
    [string] $DatabaseUrl = $(
        if ($env:DATABASE_URL) { $env:DATABASE_URL } else { "sqlite://assistant.db" }
    )
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ($DatabaseUrl -notmatch '^sqlite://([^?]+)$') {
    throw "DatabaseUrl must be a local SQLite URL without query parameters."
}

$repositoryRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$databasePath = [System.IO.Path]::GetFullPath($Matches[1], $repositoryRoot)
$relativePath = [System.IO.Path]::GetRelativePath($repositoryRoot, $databasePath)
if ([System.IO.Path]::GetExtension($databasePath) -ne ".db") {
    throw "Refusing to reset a path that does not end in .db."
}
if ([System.IO.Path]::IsPathRooted($relativePath) -or $relativePath -eq ".." -or $relativePath.StartsWith("..$([System.IO.Path]::DirectorySeparatorChar)")) {
    throw "Refusing to reset a database outside the repository."
}

foreach ($path in @($databasePath, "$databasePath-shm", "$databasePath-wal")) {
    Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
}

& cargo sqlx database create --database-url $DatabaseUrl
if ($LASTEXITCODE -ne 0) {
    throw "Failed to create the database. Is cargo-sqlx installed?"
}

& cargo sqlx migrate run --database-url $DatabaseUrl
if ($LASTEXITCODE -ne 0) {
    throw "Failed to apply database migrations."
}

"Reset database at $relativePath"
