# Taskbar trial

With Veto installed, run this from the repository on Windows 11 x64.

~~~powershell
.\taskbar\trial.ps1
~~~

The script builds the plugin and opens Veto above the taskbar using [TrafficMonitor Lite 1.86](https://github.com/zhongyang219/TrafficMonitor/releases/tag/V1.86). The panel stays on top. Click the shield or its time to close or reopen it.

The shield is gray when stopped and green while blocking. Timed sessions show the remaining time in **HH:MM:SS**. A dash means the status is unavailable.

Right-click the badge and choose **Exit taskbar widget** to close the widget. The Veto service keeps running.
