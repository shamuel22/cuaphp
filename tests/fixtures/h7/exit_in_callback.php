<?php // exit() inside nested callbacks still runs the shutdown sequence.
class X{function __destruct(){echo "xd\n";}} $x=new X; register_shutdown_function(function(){ echo "sd\n"; });
function g(){ try{ yield 1; exit(3); } finally { echo "never\n"; } }
array_map(function($v){ foreach(g() as $z) echo $z,"\n"; echo "no\n"; },[1]); echo "no2\n";
