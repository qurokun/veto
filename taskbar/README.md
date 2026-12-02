# Taskbar trial

With Veto installed, run this from the repository on Windows 11 x64.

~~~powershell
.\taskbar\trial.ps1
~~~

The script builds the plugin and starts the taskbar widget using [TrafficMonitor Lite 1.86](https://github.com/zhongyang219/TrafficMonitor/releases/tag/V1.86). Hover over the shield or its timer to open Veto. The panel stays open while the pointer is over the badge or the panel and closes after the pointer leaves both.

The shield is gray when stopped and green while blocking. Timed sessions show the remaining time in **HH:MM:SS**. A dash means the status is unavailable.

Right-click the badge and choose **Move left** or **Move right** to adjust its position in steps of 8 logical pixels. Veto remembers the position for the current user. Choose **Exit taskbar widget** to close the widget. The Veto service keeps running.
