`work checks` ends every process a check leaves running, and names it. A boxed session's rows now run
under the host's own `work`, mounted into the check's container at `/spira-bin/work`, so a declared
check image must be able to run that binary.
