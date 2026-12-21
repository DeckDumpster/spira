# pressure-check

Every wake asks `source-disk.series.push`, which pushes the series the alert rules read, and requests `sentinel-pass.host_section`, which publishes the pressure band and the host
section as the tower's conditions pass did after its checks. It raises nothing.
