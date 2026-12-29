"""Run a script or module in its selected interpreter after the IDE attaches."""
import importlib.util
import os
import runpy
import sys

directory = os.path.dirname(__file__)
fallback, mode, entry = sys.argv[1:4]
sys.argv = sys.argv[3:]
if not getattr(sys.flags, 'safe_path', False):
    sys.path[0] = os.getcwd() if mode == '-m' else os.path.dirname(os.path.realpath(entry))

if importlib.util.find_spec('debugpy') is None and fallback:
    sys.path.append(fallback)
if importlib.util.find_spec('debugpy') is None:
    print('Tanzanite: install debugpy in the selected Python environment to debug this resource.',
          file=sys.stderr)
else:
    import debugpy
    debugpy.configure(subProcess=False)
    _, port = debugpy.listen(('127.0.0.1', 0))
    with open(os.path.join(directory, 'port'), 'x', encoding='ascii') as marker:
        marker.write(str(port))
    debugpy.wait_for_client()

if mode == '-m':
    runpy.run_module(entry, run_name='__main__', alter_sys=True)
else:
    runpy.run_path(entry, run_name='__main__')
