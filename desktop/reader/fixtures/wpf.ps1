# 試験用の WPF の画面。`-Many` を付けると、ボタン（`-Texts` も付ければ文）をその数だけ並べた画面になる。
# `-Pages` を付けると、選ばれたタブがページの中身を持つ。`-Closable` も付ければ、タブの見出しに閉じるボタンが付く。
param([int]$Many = 0, [string]$Title = 'TITLE-MARK - WPF', [string]$Report = '', [switch]$Slider, [switch]$Texts, [switch]$Pages, [switch]$Closable, [string]$GrowWhen = '')
Add-Type -AssemblyName PresentationFramework
$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Width="640" Height="560" Left="40" Top="40" ShowActivated="True">
  <DockPanel>
    <Menu DockPanel.Dock="Top">
      <MenuItem Header="File"><MenuItem Header="Open"/></MenuItem>
      <MenuItem Header="Edit" IsEnabled="False"/>
    </Menu>
    <StackPanel x:Name="Body" Margin="8">
      <Button x:Name="Save" Content="Save" Width="120" Height="30" HorizontalAlignment="Left"/>
      <Button x:Name="Locked" Content="Locked" IsEnabled="False"/>
      <CheckBox x:Name="Auto" Content="Auto save" IsChecked="True"/>
      <RadioButton Content="Fast" IsChecked="True"/>
      <TextBox x:Name="Who" AutomationProperties.Name="Your name" Text="VALUE-MARK"/>
      <PasswordBox x:Name="Secret" AutomationProperties.Name="Secret code"/>
      <ComboBox AutomationProperties.Name="Section" SelectedIndex="0"><ComboBoxItem Content="COMBO-MARK"/></ComboBox>
      <TextBlock Text="BODY-MARK"/>
      <TabControl x:Name="Tabs" Height="60"><TabItem Header="General"/><TabItem Header="Detail"/></TabControl>
      <ListBox><ListBoxItem Content="ITEM-MARK"/></ListBox>
      <ListView x:Name="Table" Height="70"><ListView.View><GridView>
        <GridViewColumn Header="COLUMN-MARK" DisplayMemberBinding="{Binding}"/></GridView></ListView.View></ListView>
    </StackPanel>
  </DockPanel>
</Window>
'@
$window = [Windows.Markup.XamlReader]::Parse($xaml)
$window.Title = $Title
$body = $window.FindName('Body')
$hidden = 'HIDDEN-MARK'
$window.FindName('Secret').Password = $hidden
$window.FindName('Table').Items.Add('CELL-MARK') | Out-Null
$window.FindName('Save').Add_Click({ $window.FindName('Auto').IsChecked = $false })
if ($Slider) {
  # 数値の値（RangeValue）だけを持ち、文字列の値を持たない部品。
  $knob = New-Object Windows.Controls.Slider
  $knob.Maximum = 100
  $knob.Value = 37.5
  [Windows.Automation.AutomationProperties]::SetName($knob, 'Volume')
  $body.Children.Insert(0, $knob)
}
if ($Pages) {
  $tabs = $window.FindName('Tabs')
  $tabs.Height = 110
  # 画面の外に出ないよう、いちばん上に置く。
  $body.Children.Remove($tabs)
  $body.Children.Insert(0, $tabs)
  $page = New-Object Windows.Controls.StackPanel
  $button = New-Object Windows.Controls.Button
  $button.Content = 'General options'
  $page.Children.Add($button) | Out-Null
  $box = New-Object Windows.Controls.TextBox
  [Windows.Automation.AutomationProperties]::SetName($box, 'General name')
  $page.Children.Add($box) | Out-Null
  $tabs.Items[0].Content = $page
  if ($Closable) {
    $header = New-Object Windows.Controls.StackPanel
    $header.Orientation = 'Horizontal'
    $label = New-Object Windows.Controls.TextBlock
    $label.Text = 'General'
    $header.Children.Add($label) | Out-Null
    $close = New-Object Windows.Controls.Button
    $close.Content = 'x'
    $close.Width = 16
    $header.Children.Add($close) | Out-Null
    $tabs.Items[0].Header = $header
    [Windows.Automation.AutomationProperties]::SetName($tabs.Items[0], 'General')
  }
}
$fill = {
  param([int]$count)
  $body.Children.Clear()
  $wrap = New-Object Windows.Controls.WrapPanel
  for ($i = 0; $i -lt $count; $i++) {
    if ($Texts) {
      $part = New-Object Windows.Controls.TextBlock
      $part.Text = "b$i"
    } else {
      $part = New-Object Windows.Controls.Button
      $part.Content = "b$i"
    }
    $part.Width = 6; $part.Height = 5; $part.FontSize = 2
    $wrap.Children.Add($part) | Out-Null
  }
  $body.Children.Add($wrap) | Out-Null
}
if ($GrowWhen) {
  # このファイルができたら、同じ窓のまま部品を 1 万個に増やし、題名を変えて知らせる。
  $waiting = New-Object Windows.Threading.DispatcherTimer
  $waiting.Interval = [TimeSpan]::FromMilliseconds(200)
  $waiting.Add_Tick({
    if (Test-Path $GrowWhen) { $waiting.Stop(); & $fill 10000; $window.Title = 'GROWN' }
  })
  $waiting.Start()
} elseif ($Many -gt 0) { & $fill $Many }
if ($Report) {
  $write = {
    if ($window.WindowState -eq 'Minimized') { return }
    $lines = foreach ($name in 'Save', 'Auto', 'Who', 'Secret') {
      $part = $window.FindName($name)
      $from = $part.PointToScreen((New-Object Windows.Point 0, 0))
      $to = $part.PointToScreen((New-Object Windows.Point $part.ActualWidth, $part.ActualHeight))
      "$name $($from.X) $($from.Y) $($to.X - $from.X) $($to.Y - $from.Y)"
    }
    Set-Content -Path $Report -Value $lines
  }
  $window.Add_ContentRendered($write)
  # 動かしたり大きさを変えたりした後の位置に書き直す。
  $timer = New-Object Windows.Threading.DispatcherTimer
  $timer.Interval = [TimeSpan]::FromSeconds(1)
  $timer.Add_Tick($write)
  $timer.Start()
}
if ($Many -gt 0) {
  # 並べ終わって表示されたことを、読まれる前に知らせる。
  $window.Add_ContentRendered({ $window.Title = 'READY' })
}
$window.ShowDialog() | Out-Null
