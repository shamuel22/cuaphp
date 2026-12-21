<?php // @ depth is restored when an exception unwinds past it.
function t(){ throw new Exception("e"); }
try { @t(); } catch(Exception $e){ echo "c\n"; }
echo $undef; echo "end\n";
