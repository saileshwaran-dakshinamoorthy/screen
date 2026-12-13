function Read-GuideBotMsiIdentity([Parameter(Mandatory)][string]$Path) {
    $installer = $null; $database = $null
    try {
        $installer = New-Object -ComObject WindowsInstaller.Installer
        $database = $installer.GetType().InvokeMember('OpenDatabase', [Reflection.BindingFlags]::InvokeMethod, $null, $installer, @($Path, 0))
        $properties = @{}
        foreach ($property in @('ProductName', 'ProductVersion', 'UpgradeCode')) {
            $view = $null; $record = $null
            try {
                $query = "SELECT ``Value`` FROM ``Property`` WHERE ``Property``='$property'"
                $view = $database.GetType().InvokeMember('OpenView', [Reflection.BindingFlags]::InvokeMethod, $null, $database, @($query))
                [void]$view.GetType().InvokeMember('Execute', [Reflection.BindingFlags]::InvokeMethod, $null, $view, $null)
                $record = $view.GetType().InvokeMember('Fetch', [Reflection.BindingFlags]::InvokeMethod, $null, $view, $null)
                if (!$record) { throw "Missing MSI property: $property" }
                $properties[$property] = [string]$record.GetType().InvokeMember('StringData', [Reflection.BindingFlags]::GetProperty, $null, $record, @(1))
            } finally {
                if ($record) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($record) }
                if ($view) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view) }
            }
        }
        return [pscustomobject]$properties
    } finally {
        if ($database) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($database) }
        if ($installer) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer) }
    }
}
