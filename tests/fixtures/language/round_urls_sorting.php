<?php
foreach ([[0.285,2],[1.955,2],[5.055,2],[5.045,2],[1234567.891,-3],[-0.4,0],[2.5,0],[-2.5,0],[1.45,1],[999.99,1],[0.05,0],[9.5,0],[1e20,2],[1241757,-3],[55,-2],[50,-2],[49,-2],[3.0E-5,5],[1.0E-10,3],[-1.5,0],[12345678901234567.0,-1]] as [$v,$p]) {
 foreach (RoundingMode::cases() as $m) echo json_encode(round($v,$p,$m)),' ';
 echo "\n";
}
foreach (['http://u:p@h:8080/a/b?x=1#f','//h/p','/a:80','/a:b','h:80','h:80/x','mailto:a@b','file:///etc','file:///C:/x','http://','x://::abc/?','http:///a','//u@h:99999/','?a=1','#f','','a?b#c','http://h?q','http://[::1]:80/','x:','x:/y','http://h:/x','http://h:0/','a:b:80',':80','//h:80/x:1',"ht\x01tp://a\x02b/",'http://a.b:65536','/x?u=http://a:80/','64.246.30.37','http://?','php://filter/read=x/resource=a:80'] as $u) echo $u,' => ',json_encode(parse_url($u)),"\n";
$a=range(1,40); usort($a, fn($x,$y)=>$y%7<=>$x%7); echo implode(',',$a),"\n";
$n=["img12","img10","IMG2","img1","img01","a 1","a  2"]; natcasesort($n); print_r($n);
ob_start(fn($b)=>'['.$b.']',4); echo 'ab'; echo 'cdef'; echo 'g'; ob_end_flush();
