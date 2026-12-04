"""M0 spike: rerun a command N times with a 3 s gap, to emulate a daemon restart after the crash tool."""
import subprocess, sys, time

for _ in range(int(sys.argv[1])):
    subprocess.run([sys.executable, "-I"] + sys.argv[2:])
    time.sleep(3)
